//! Live check of KotoPlay + MegaPlay: `cargo test --test kotoplay_live -- --ignored --nocapture`.

use moviebox_tui::providers::kotoplay::{KotoPlayClient, embed_link};
use moviebox_tui::providers::models::MediaType;

#[tokio::test]
#[ignore = "talks to kotoplay.to and megaplay.buzz"]
async fn search_details_streams_and_playlist() {
    let client = KotoPlayClient::new();
    let results = client.search("one piece").await.expect("search");
    let hit = results
        .iter()
        .find(|r| r.id.value.starts_with("one-piece"))
        .expect("One Piece in results");
    println!("search: {} results, first {:?}", results.len(), hit.title);

    let details = client.details(&hit.id.value).await.expect("details");
    assert_eq!(details.media_type, MediaType::Series);
    let episodes = &details.seasons[0].episodes;
    println!(
        "details: {} episodes, e1 = {:?}",
        episodes.len(),
        episodes[0].title
    );
    assert!(episodes.len() > 100);

    let releases = client
        .episode_streams(&hit.id.value, 1, 1)
        .await
        .expect("streams");
    for release in &releases {
        let mirror = &release.mirrors[0];
        println!(
            "{} | {} | {}",
            mirror.label,
            release.language.as_deref().unwrap_or("-"),
            mirror.resolver_url
        );
    }
    assert!(
        releases
            .iter()
            .any(|r| r.mirrors[0].label.starts_with("[SUB]"))
    );

    // The playlist answers with the mirror's own headers.
    let first = &releases[0];
    let mut request = reqwest::Client::new().get(&first.mirrors[0].resolver_url);
    for (name, value) in &first.mirrors[0].headers {
        request = request.header(name, value);
    }
    let response = request.send().await.expect("playlist");
    assert!(
        response.status().is_success(),
        "playlist status {}",
        response.status()
    );
    let body = response.text().await.unwrap();
    assert!(body.starts_with("#EXTM3U"));

    // The resource id resolves again (fresh link) and lists subtitles.
    let resource = first.resource_id.as_deref().expect("resource id");
    assert!(embed_link(resource).is_some());
    let again = client
        .resolve_resource(resource)
        .await
        .expect("kotoplay id")
        .expect("re-resolve");
    println!("re-resolved: {} subtitles {:?}", again.url, again.subtitles);
    assert!(!again.subtitles.is_empty());
}
