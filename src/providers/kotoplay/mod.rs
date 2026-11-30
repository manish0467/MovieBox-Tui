pub mod client;
pub mod megaplay;
pub(crate) mod models;
#[cfg(test)]
mod tests;

pub use client::{KotoPlayClient, KotoPlayError, MegaPlayStream, RESOURCE_PREFIX, embed_link};
pub use models::Span;

use super::models::{CatalogItem, MediaDetails, ProviderError, ProviderKind, Release};
use super::{Provider, ProviderCapabilities, ReleaseProvider};

impl Provider for KotoPlayClient {
    fn id(&self) -> ProviderKind {
        ProviderKind::KotoPlay
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_search: true,
            supports_pagination: false,
            supports_series: true,
            supports_subtitles: true,
            supports_homepage: false,
        }
    }

    async fn search(&self, query: &str, _page: usize) -> Result<Vec<CatalogItem>, ProviderError> {
        self.search(query).await.map_err(ProviderError::from)
    }

    async fn details(&self, id: &str) -> Result<MediaDetails, ProviderError> {
        self.details(id).await.map_err(ProviderError::from)
    }
}

impl ReleaseProvider for KotoPlayClient {
    async fn episode_streams(
        &self,
        id: &str,
        season: usize,
        episode: usize,
    ) -> Result<Vec<Release>, ProviderError> {
        self.episode_streams(id, season, episode)
            .await
            .map_err(ProviderError::from)
    }
}
