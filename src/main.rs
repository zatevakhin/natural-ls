use std::sync::Arc;
#[macro_use]
extern crate num_derive;

use anyhow::Result;
use clap::Parser;
use std::io::stderr;
use tower_lsp::lsp_types::*;
use crate::documents::{DocumentQuery, RegistryReply};
use tower_lsp::{Client, LanguageServer, LspService, Server};
use tracing::{debug, error, info};

use tower_lsp::jsonrpc::Result as JsonRpcResult;
mod natural_ls;
mod pos;
mod tokens;
use crate::natural_ls::InitializationOptions;
use crate::natural_ls::server_capabilities;
use crate::pos::{POSModel, Language};
use natural_ls::TextItem;
use std::collections::HashMap;
use tokio::net::TcpListener;
use tokio::task::block_in_place;
mod documents;
use crate::documents::{DocumentInfo, DocumentRegistry};
use tokio_gen_server::actor::{ActorExt, ActorRef};

mod two;
#[derive(clap::ValueEnum, Clone, Debug)]
enum Mode {
    Stdio,
    Tcp,
}

#[derive(Parser)]
#[command(name = "natural-ls")]
#[command(about = "Natural Language Server Protocol server")]
struct Args {
    /// Transport mode
    #[arg(long, default_value = "stdio")]
    mode: Mode,

    /// Port for TCP mode
    #[arg(long, default_value_t = 6969)]
    port: u16,

    /// Language for POS tagging
    #[arg(long, value_enum)]
    language: Option<Language>,
}

#[derive(Debug)]
struct NaturalLanguageServerBackend {
    client: Client,
    document_registry: ActorRef<DocumentRegistry>,
}

impl NaturalLanguageServerBackend {
    pub fn new(client: Client, model: POSModel) -> Self {
        let document_registry = DocumentRegistry::new(Arc::new(model));
        Self {
            client,
            document_registry: document_registry.spawn().1,
        }
    }

    async fn on_change(&self, item: TextItem) {
        println!("{:?}", item);
        self.document_registry
            .cast(DocumentInfo::Item(item))
            .await
            .unwrap();
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for NaturalLanguageServerBackend {
    async fn initialized(&self, params: InitializedParams) {
        info!("initialized");
        println!("initialized params: {:?}", params);
        let _ = self
            .client
            .log_message(MessageType::INFO, "LSP ready")
            .await;
    }

    async fn initialize(
        &self,
        InitializeParams {
            initialization_options,
            ..
        }: InitializeParams,
    ) -> JsonRpcResult<InitializeResult> {
        println!("initialize opts: {:?}", initialization_options);

        if let Some(InitializationOptions {
            token_map_update: Some(update),
        }) = initialization_options.and_then(|options| {
            println!("init options: {:?}", options);
            serde_json::from_value(options)
                .map_err(|err| {
                    error!(?err, "Initialization options.");
                    self.client.log_message(
                        MessageType::ERROR,
                        format!("Invalid initialization options: {err:?}"),
                    )
                })
                .ok()
        }) {
            debug!(?update, "Token map options.");
        }
        let capabilities = server_capabilities();
        println!("capabilities: {:?}", capabilities);
        Ok(InitializeResult {
            capabilities: capabilities,
            ..Default::default()
        })
    }
    async fn shutdown(&self) -> JsonRpcResult<()> {
        info!("shutdown");
        // do any cleanup you want here
        Ok(())
    }

    async fn did_open(
        &self,
        DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri, version, text, ..
            },
        }: DidOpenTextDocumentParams,
    ) {
        info!(uri = uri.path(), "Opened.");
        self.on_change(TextItem { uri, text, version }).await;
    }

    async fn did_change(
        &self,
        DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri, version },
            mut content_changes,
        }: DidChangeTextDocumentParams,
    ) {
        info!(uri = uri.path(), "Changed.");
        debug_assert_eq!(content_changes.len(), 1, "We only take full changes.");
        // TODO: Handle partial changes in `range`.
        let TextDocumentContentChangeEvent { text, .. } = content_changes.pop().unwrap();
        self.on_change(TextItem { uri, text, version }).await
    }

    async fn did_close(
        &self,
        DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
        }: DidCloseTextDocumentParams,
    ) {
        info!(uri = uri.path(), "Closed.");
        self.document_registry
            .cast(DocumentInfo::Discard(uri))
            .await
            .unwrap();
    }

    async fn semantic_tokens_full(
        &self,
        SemanticTokensParams {
            text_document: TextDocumentIdentifier { uri },
            ..
        }: SemanticTokensParams,
    ) -> JsonRpcResult<Option<SemanticTokensResult>> {
        info!(uri = uri.path(), "Full semantic tokens requested.");
        let maybe_reply = self.document_registry.call(DocumentQuery::SemanticTokens(uri)).await;
        info!("reply: {:?}", maybe_reply);
        Ok(maybe_reply.ok().and_then(|reply| {
            match reply {
                RegistryReply::SemanticTokens(data) => {
                    info!("Sending full semantic tokens.");
                    Some(SemanticTokensResult::Tokens(SemanticTokens {
                        result_id: None,
                        data,
                    }))
                }
                _ => None,
            }
        }))
    }

    async fn hover(&self, params: HoverParams) -> JsonRpcResult<Option<Hover>> {
        let HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position,
            },
            ..
        } = params;
        info!(uri = uri.path(), ?position, "Hover requested.");
        let maybe_reply = self.document_registry.call(DocumentQuery::Hover(uri, position)).await;
        Ok(maybe_reply.ok().and_then(|reply| {
            match reply {
                RegistryReply::Hover(hover) => hover,
                _ => None,
            }
        }))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_writer(stderr).init();

    let args = Args::parse();

    let model = block_in_place(|| POSModel::load_pos_model(args.language))?;

    let (service, io) = LspService::new(|client| NaturalLanguageServerBackend::new(client, model));
    Ok(match args.mode {
        Mode::Stdio => {
            Server::new(tokio::io::stdin(), tokio::io::stdout(), io)
                .serve(service)
                .await;
        }
        Mode::Tcp => {
            let listener = TcpListener::bind(format!("127.0.0.1:{}", args.port))
                .await
                .expect("Failed to bind TCP listener");
            info!(
                "Natural Language Server listening on TCP 127.0.0.1:{}",
                args.port
            );
            let (stream, addr) = listener
                .accept()
                .await
                .expect("Failed to accept TCP connection");
            info!("Accepted connection from {}", addr);
            let (read, write) = tokio::io::split(stream);
            Server::new(read, write, io).serve(service).await;
        }
    })
}
