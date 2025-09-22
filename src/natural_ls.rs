use crate::pos::PartOfSpeech;
use crate::tokens::{TokenTypeNModifiers, semantic_token_modifiers, semantic_token_types};
use serde::Deserialize;
use std::collections::HashMap;
use tower_lsp::lsp_types::*;

#[derive(Clone, Debug)]
pub struct TextItem {
    pub uri: Url,
    pub text: String,
    pub version: i32,
}

pub fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        // TODO: Implement incremental change.
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: semantic_token_types(),
                    token_modifiers: semantic_token_modifiers(),
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                // NOTE: Neovim does not support `range`, so we do not either.
                ..Default::default()
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        ..Default::default()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct InitializationOptions {
    pub token_map_update: Option<HashMap<PartOfSpeech, Option<TokenTypeNModifiers>>>,
}
