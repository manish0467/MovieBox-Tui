use super::client::{
    catalog_item, chapter_episode, decode_entities, embed_link, media_details, media_type,
    pick_chapter, subtitles,
};
use super::megaplay::{decrypt, player_id, stream_url};
use super::models::{AnimeList, ServersResponse, SourcesResponse};
use crate::providers::models::{MediaType, ProviderKind};

/// A real `getSourcesNew` answer for One Piece episode 1 (sub, HD-1), captured on 2026-11-30.
const SOURCES: &str = r#"{"tracks":[{"file":"https://315nk.distantdaydreams.org/anime/f899139df5e1059396431415e770c6dd/61b87186ab260d05003427e16ccf5657/subtitles/eng-2.vtt","label":"English","kind":"captions","default":true},{"file":"https://example.com/thumbs.vtt","label":"","kind":"thumbnails"}],"t":1,"intro":{"start":31,"end":111},"outro":{"start":1376,"end":1447},"server":4,"enc":"wdeBruh3qqn_i5wUNnyaPcXqidp1UWP84FfPHzGyKXA2hDZBfMCmZ4FLvs7_pQuH549Eptax8UOjAJyRIZfrRhUGUKy9OBeGh2yB_-m_JLAlLnWTLzYZC3_C5I4ltveYoiaU66Do9RgI9bCetmk_o87-sd66brXnWV1MbjhLnjw"}"#;
const DECRYPTED: &str = "https://fetch.nexabloom.top/anime/f899139df5e1059396431415e770c6dd/61b87186ab260d05003427e16ccf5657/master.m3u8";

#[test]
fn the_captured_enc_decrypts_to_the_hls_link() {
    assert_eq!(decrypt("wdeBruh3qqn_i5wUNnyaPcXqidp1UWP84FfPHzGyKXA2hDZBfMCmZ4FLvs7_pQuH549Eptax8UOjAJyRIZfrRhUGUKy9OBeGh2yB_-m_JLAlLnWTLzYZC3_C5I4ltveYoiaU66Do9RgI9bCetmk_o87-sd66brXnWV1MbjhLnjw").as_deref(), Ok(DECRYPTED));
    // Padded base64url is fine too.
    let padded = format!(
        "{}==",
        "wdeBruh3qqn_i5wUNnyaPcXqidp1UWP84FfPHzGyKXA2hDZBfMCmZ4FLvs7_pQuH549Eptax8UOjAJyRIZfrRhUGUKy9OBeGh2yB_-m_JLAlLnWTLzYZC3_C5I4ltveYoiaU66Do9RgI9bCetmk_o87-sd66brXnWV1MbjhLnjw"
    );
    assert_eq!(decrypt(&padded).as_deref(), Ok(DECRYPTED));
    assert!(decrypt("not base64 !!").is_err());
    assert!(decrypt("AAAAAAAAAAAAAAAAAAAAAA").is_err());
}

#[test]
fn sources_give_the_link_subtitles_and_skip_times() {
    let sources: SourcesResponse = serde_json::from_str(SOURCES).unwrap();
    assert_eq!(stream_url(&sources).as_deref(), Ok(DECRYPTED));
    let subs = subtitles(&sources);
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].name, "English");
    assert!(subs[0].url.ends_with("eng-2.vtt"));
    assert_eq!(sources.intro.map(|s| (s.start, s.end)), Some((31, 111)));

    let plain: SourcesResponse = serde_json::from_str(
        r#"{"sources":[{"file":"https://cdn.example/a.m3u8","type":"hls"}],"tracks":null}"#,
    )
    .unwrap();
    assert_eq!(
        stream_url(&plain).as_deref(),
        Ok("https://cdn.example/a.m3u8")
    );
    let none: SourcesResponse = serde_json::from_str(r#"{"tracks":[]}"#).unwrap();
    assert!(stream_url(&none).is_err());
}

#[test]
fn the_player_id_is_read_in_any_attribute_order() {
    let real = r#"<div class="wrap"><div class="fix-area" id="megaplay-player"
                data-id="36396"
                data-realid="2142"
                data-mediaid="1774"
                data-fileversion="0"></div></div>"#;
    assert_eq!(player_id(real).as_deref(), Some("36396"));
    assert_eq!(
        player_id(r#"<div data-id="12" id="megaplay-player">"#).as_deref(),
        Some("12")
    );
    assert_eq!(player_id(r#"<div data-id="12" id="other">"#), None);
    assert_eq!(player_id(r#"<div id="megaplay-player" data-id="">"#), None);
}

#[test]
fn search_results_map_to_catalog_items() {
    let payload = r#"{"anime":[
        {"id":958,"slug":"naruto-eybxz","title":"Naruto","poster":"https://cdn.anipixcdn.co/thumbnail/a.jpg","type":"TV","year":2002,"episodes":"220","mal_id":20},
        {"id":2,"slug":"film-x","title":"Kimi no Na wa &amp; More","poster":null,"type":"Movie","year":null},
        {"id":3,"slug":"","title":"No slug"}
    ]}"#;
    let list: AnimeList = serde_json::from_str(payload).unwrap();
    let items: Vec<_> = list.anime.into_iter().filter_map(catalog_item).collect();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].id.provider, ProviderKind::KotoPlay);
    assert_eq!(items[0].id.value, "naruto-eybxz");
    assert_eq!(items[0].media_type, MediaType::Series);
    assert_eq!(items[0].year.as_deref(), Some("2002"));
    assert_eq!(items[1].title, "Kimi no Na wa & More");
    assert_eq!(items[1].media_type, MediaType::Movie);
    assert_eq!(items[1].poster_url, None);
}

#[test]
fn details_list_whole_episodes_as_season_one() {
    let payload = r#"{"anime":[{"id":1642,"slug":"one-piece-odmau","title":"One Piece","description":"Gold Roger&#39;s treasure.","genres":[{"slug":"action","name":"Action"}],"poster":"https://cdn/p.jpg","year":1999,"type":"TV","duration":"24",
        "chapters":[{"id":30298,"chapter_number":"1","title":"I&#39;m Luffy!","is_sub":1,"is_dub":1,"s_id":2142},
                    {"id":30299,"chapter_number":"1.5","title":"Recap"},
                    {"id":30300,"chapter_number":"2","title":""}]}]}"#;
    let list: AnimeList = serde_json::from_str(payload).unwrap();
    let anime = list.anime.into_iter().next().unwrap();
    assert_eq!(pick_chapter(&anime, 2).map(|c| c.id), Some(30300));
    assert_eq!(pick_chapter(&anime, 0).map(|c| c.id), Some(30298));
    assert!(pick_chapter(&anime, 9).is_none());
    assert_eq!(chapter_episode(&anime.chapters[1]), None);

    let details = media_details(anime);
    assert_eq!(details.media_type, MediaType::Series);
    assert_eq!(
        details.description.as_deref(),
        Some("Gold Roger's treasure.")
    );
    assert_eq!(details.genres, vec!["Action".to_string()]);
    assert_eq!(details.duration.as_deref(), Some("24m"));
    assert_eq!(details.seasons.len(), 1);
    let episodes = &details.seasons[0].episodes;
    assert_eq!(
        episodes.iter().map(|e| e.number).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(episodes[0].title.as_deref(), Some("I'm Luffy!"));
    assert_eq!(episodes[1].title.as_deref(), Some("Episode 2"));
}

#[test]
fn servers_deserialize_with_sub_and_dub() {
    let payload = r#"{"ok":true,"chapter_id":30298,"s_id":"2142","servers":{"dub":[{"name":"HD-1","link":"https:\/\/megaplay.buzz\/stream\/s-2\/2142\/dub?s=tcdn","skip_data":{"intro":[0,0],"outro":[0,0]}}],"sub":[{"name":"HD-1","link":"https:\/\/megaplay.buzz\/stream\/s-2\/2142\/sub?s=tcdn"},{"name":"Vidstream-2","link":"https:\/\/megaplay.buzz\/stream\/s-2\/2142\/sub"}]}}"#;
    let parsed: ServersResponse = serde_json::from_str(payload).unwrap();
    assert!(parsed.ok);
    assert_eq!(parsed.servers.sub.len(), 2);
    assert_eq!(
        parsed.servers.dub[0].link,
        "https://megaplay.buzz/stream/s-2/2142/dub?s=tcdn"
    );
    let empty: ServersResponse =
        serde_json::from_str(r#"{"ok":false,"servers":{"sub":null}}"#).unwrap();
    assert!(!empty.ok && empty.servers.sub.is_empty());
}

#[test]
fn resource_ids_carry_only_megaplay_links() {
    assert_eq!(
        embed_link("kotoplay:https://megaplay.buzz/stream/s-2/2142/sub"),
        Some("https://megaplay.buzz/stream/s-2/2142/sub")
    );
    assert_eq!(embed_link("kotoplay:https://evil.example/x"), None);
    assert_eq!(embed_link("12345"), None);
}

#[test]
fn small_helpers() {
    assert_eq!(media_type("Movie"), MediaType::Movie);
    assert_eq!(media_type("OVA"), MediaType::Series);
    assert_eq!(
        decode_entities("A &amp; B &#x27;c&#39; &bogus; &"),
        "A & B 'c' &bogus; &"
    );
    assert_eq!(
        ProviderKind::parse("kotoplay"),
        Some(ProviderKind::KotoPlay)
    );
    assert_eq!(ProviderKind::KotoPlay.cache_key(), "kotoplay");
    assert_eq!(ProviderKind::KotoPlay.label(), "KotoPlay");
}
