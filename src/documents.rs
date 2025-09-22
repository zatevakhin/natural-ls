use crate::HashMap;
use crate::natural_ls::TextItem;
use crate::pos::{POSModel, POSToken, PartOfSpeech};
use crate::tokens::{TokenMap, TokenTypeNModifiers, semantic_tokens};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio_gen_server::actor::{Actor, ActorEnv, ActorRef};
use tower_lsp::lsp_types::{Hover, HoverContents, MarkedString, Position, SemanticToken};

use crate::Url;
use crate::two::Two;
use anyhow::Result;
use drop_this::*;
use ropey::Rope;
use tokio::task::spawn_blocking;
use tracing::{debug, error};

pub struct DocumentRegistry {
    model: Arc<POSModel>,
    documents: HashMap<Url, DocumentStore>,
    token_map: TokenMap,
}

impl DocumentRegistry {
    pub fn new(model: Arc<POSModel>) -> Self {
        Self {
            model,
            documents: Default::default(),
            token_map: Default::default(),
        }
    }
}

#[derive(Debug)]
pub enum DocumentQuery {
    SemanticTokens(Url),
    Hover(Url, Position),
}

#[derive(Debug)]
pub enum RegistryReply {
    SemanticTokens(Vec<SemanticToken>),
    Hover(Option<Hover>),
}

impl Actor for DocumentRegistry {
    type Call = DocumentQuery;
    type Cast = DocumentInfo;
    type Reply = RegistryReply;

    async fn handle_cast(&mut self, msg: Self::Cast, env: &mut ActorEnv<Self>) -> Result<()> {
        match msg {
            DocumentInfo::Item(item) => {
                let store = self.documents.entry(item.uri.clone()).or_default();
                if store.latest_version < item.version {
                    debug!(
                        uri = item.uri.path(),
                        item.version, "Scheduling processing latest-version document."
                    );
                    store.latest_version = item.version;
                    schedule_document_processing(item, store, &self.model, &env.ref_);
                }
            }

            DocumentInfo::Predicted(uri, document) => {
                debug!(uri = uri.path(), document.version, "Received prediction.");
                if let Some(store) = self.documents.get_mut(&uri) {
                    store.processing = false;
                    let maybe_reply = match store.queued {
                        // Leave one reply for after the new document is processed.
                        Some(_) => store.delayed_replies.take_older(),
                        None => store.delayed_replies.take_newer_n_clear(),
                    };
                    if let Some(reply) = maybe_reply {
                        debug!(uri = uri.path(), "Sending delayed reply.");
                        let tokens =
                            semantic_tokens(&document.text, &document.tokens, &self.token_map);
                        reply
                            .send(RegistryReply::SemanticTokens(tokens))
                            .drop_result();
                    }
                    store.document = Some(document);
                    if let Some(queued) = store.queued.take() {
                        schedule_document_processing(queued, store, &self.model, &env.ref_);
                    }
                } else {
                    debug!("Discarding uninteresting prediction.");
                }
            }
            DocumentInfo::Discard(uri) => _ = self.documents.remove(&uri),
            DocumentInfo::TokenMapUpdate(update) => self.token_map.extend(update),
        }
        Ok(())
    }

    async fn handle_call(
        &mut self,
        msg: Self::Call,
        _env: &mut ActorEnv<Self>,
        reply_sender: oneshot::Sender<Self::Reply>,
    ) -> Result<()> {
        match msg {
            DocumentQuery::SemanticTokens(uri) => {
                let store = self.documents.entry(uri).or_default();
                match (store.processing, &store.document) {
                    (false, Some(Document { text, tokens, .. })) => {
                        let tokens = semantic_tokens(text, tokens, &self.token_map);
                        reply_sender
                            .send(RegistryReply::SemanticTokens(tokens))
                            .drop_result();
                    }
                    _ => _ = store.delayed_replies.push(reply_sender),
                }
            }
            DocumentQuery::Hover(uri, position) => {
                let store = self.documents.entry(uri).or_default();
                if let Some(Document { text, tokens, .. }) = &store.document {
                    let char_offset =
                        text.line_to_char(position.line as usize) + position.character as usize;
                    let idx = tokens
                        .partition_point(|token| (token.offset_begin as usize) <= char_offset);
                    let hover = if idx > 0 {
                        let token = &tokens[idx - 1];
                        if (token.offset_begin as usize) <= char_offset
                            && char_offset < (token.offset_end as usize)
                        {
                            Some(Hover {
                                contents: HoverContents::Scalar(MarkedString::String(format!(
                                    "Part of speech: {}\nConfidence: {:.2}\nTag: {:?}",
                                    token.tag.full_name(),
                                    token.score,
                                    token.tag
                                ))),
                                range: None, // Could compute range if needed
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    reply_sender.send(RegistryReply::Hover(hover)).drop_result();
                } else {
                    reply_sender.send(RegistryReply::Hover(None)).drop_result();
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum DocumentInfo {
    /// Document item from the language client.
    Item(TextItem),
    /// Predicted tokens for the document.
    Predicted(Url, Document),
    /// Forget about the document.
    Discard(Url),
    /// Instruction to update the token map.
    TokenMapUpdate(HashMap<PartOfSpeech, Option<TokenTypeNModifiers>>),
}

#[derive(Debug)]
struct DocumentStore {
    /// The document waiting to be processed.
    queued: Option<TextItem>,
    /// If a document is being processed.
    processing: bool,
    /// The processed document.
    document: Option<Document>,
    /// Replies to be made after processing the document.
    delayed_replies: Two<oneshot::Sender<RegistryReply>>,
    latest_version: i32,
}

impl Default for DocumentStore {
    fn default() -> Self {
        Self {
            queued: Default::default(),
            processing: Default::default(),
            document: Default::default(),
            delayed_replies: Default::default(),
            latest_version: i32::MIN,
        }
    }
}

/// Document.
#[derive(Debug)]
pub struct Document {
    text: Rope,
    tokens: Vec<POSToken>,
    version: i32,
}

fn schedule_document_processing(
    item: TextItem,
    store: &mut DocumentStore,
    model: &Arc<POSModel>,
    ref_: &ActorRef<DocumentRegistry>,
) {
    if store.processing {
        debug!(
            uri = item.uri.path(),
            item.version, "Queuing for prediction."
        );
        store.queued = Some(item);
    } else {
        (store.processing, store.queued) = (true, None);
        let (model, actor_ref) = (model.clone(), ref_.clone());
        spawn_blocking(move || predict(model, item, actor_ref));
    }
}

fn predict(model: Arc<POSModel>, item: TextItem, actor_ref: ActorRef<DocumentRegistry>) {
    debug!(uri = item.uri.path(), item.version, "Predicting.");
    let mut tokens = model
        .predict(&item.text)
        .filter_map(|maybe_token| match maybe_token {
            Ok(token) => Some(token),
            Err(err) => {
                error!(?err, ?item.uri, "Tagging text.");
                None
            }
        })
        .filter(filter_token)
        .collect::<Vec<_>>();
    tokens.sort_by_key(|token| token.offset_begin);
    let document = Document {
        text: Rope::from_str(&item.text),
        tokens,
        version: item.version,
    };
    actor_ref
        .blocking_cast(DocumentInfo::Predicted(item.uri, document))
        .drop_result();
}

const TOKEN_SCORE_THRESHOLD: f64 = 1. / 3.;
/// Filter out tokens with low score or purely punctuations.
pub fn filter_token(token: &POSToken) -> bool {
    token.score > TOKEN_SCORE_THRESHOLD
        && token.word.chars().any(|char| !char.is_ascii_punctuation())
}
