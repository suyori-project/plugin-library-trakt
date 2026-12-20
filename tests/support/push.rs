use super::*;

fn history(w: &Wire, data: Value) {
    activity(w);
    let count = data.as_array().expect("fixture").len();
    w.page(data, 1, 1, count);
    activity(w);
}

async fn upsert(w: &Wire, entries: Value) -> Value {
    w.library("UpsertRemoteEntries", json!({"entries":entries}))
        .await
}

#[tokio::test]
async fn movie_writes_are_serialized_and_retries_diff_every_page() {
    let w = Wire::new().await;
    let entries = json!([{"externalId":key(MOVIE,7),"status":"WATCH_STATUS_COMPLETED",
        "completedAt":STAMP,"progressCount":1}]);
    history(&w, json!([]));
    w.queue(201, json!({"added":{"movies":1},"not_found":{"movies":[]}}));
    activity(&w);
    w.page(json!([movie(4)]), 1, 2, 2);
    w.page(json!([movie(7)]), 2, 2, 2);
    activity(&w);
    let (a, b) = tokio::join!(upsert(&w, entries.clone()), upsert(&w, entries));
    for result in [a, b] {
        assert_eq!(result["saved"][0]["externalId"]["value"], "7");
    }
    let calls = w.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path == "/sync/history")
            .count(),
        1
    );
    assert_eq!(
        calls[3].data,
        json!({"movies":[{"ids":{"trakt":7},"watched_at":STAMP}]})
    );
    assert_eq!(calls[6].query["page"], "2");
}

#[tokio::test]
async fn existing_episode_and_movie_plays_are_never_appended_again() {
    let w = Wire::new().await;
    let shows = watched();
    let id = shows[0]["show"]["ids"]["trakt"]
        .as_u64()
        .expect("provider id");
    activity(&w);
    w.page(shows, 1, 1, 1);
    w.page(json!([movie(7)]), 1, 1, 1);
    activity(&w);
    w.queue(
        200,
        json!({"added":{"episodes":2},"not_found":{"shows":[]}}),
    );
    let result = upsert(
        &w,
        json!([
            {"externalId":key(SHOW,id),"status":"WATCH_STATUS_WATCHING","progressCount":2,
                "watchedEpisodes":[{"seasonNumber":1,"episodeNumber":3},
                {"seasonNumber":2,"episodeNumber":4},{"seasonNumber":2,"episodeNumber":4},
                {"seasonNumber":0,"episodeNumber":2,"kind":"EPISODE_KIND_SPECIAL"}]},
            {"externalId":key(MOVIE,7),"status":"WATCH_STATUS_COMPLETED"}
        ]),
    )
    .await;
    assert_eq!(result["saved"].as_array().expect("saved").len(), 2);
    let calls = w.calls();
    assert_eq!(
        calls.last().expect("history").data,
        json!({"shows":[{"ids":{"trakt":id},"seasons":[
        {"number":0,"episodes":[{"number":2}]},{"number":2,"episodes":[{"number":4}]}]}]})
    );
}

#[tokio::test]
async fn incomplete_show_identity_or_unsupported_fields_fail_without_writing() {
    let w = Wire::new().await;
    let response=upsert(&w,json!([
        {"externalId":key(SHOW,1),"status":"WATCH_STATUS_WATCHING","progressCount":3},
        {"externalId":key(SHOW,2),"status":"WATCH_STATUS_COMPLETED"},
        {"externalId":key(SHOW,3),"status":"WATCH_STATUS_WATCHING","watchedEpisodes":[{"episodeNumber":2}]},
        {"externalId":key(SHOW,4),"status":"WATCH_STATUS_PAUSED"},
        {"externalId":key(MOVIE,5),"status":"WATCH_STATUS_WATCHING"},
        {"externalId":key(MOVIE,6),"scoreNormalized":80,"clearScore":true},
        {"externalId":key(MOVIE,7),"clearNotes":true},
        {"externalId":key(SHOW,8),"clearCustomLists":true}
    ])).await;
    assert_eq!(
        response["failedExternalIds"],
        json!(["1", "2", "3", "4", "5", "6", "7", "8"])
    );
    assert!(w.calls().is_empty());
}

#[tokio::test]
async fn watchlist_and_scores_handle_removal_and_partial_refusal_by_domain() {
    let w = Wire::new().await;
    history(&w, json!([]));
    w.queue(
        201,
        json!({"added":{"movies":0},"existing":{"movies":1},"not_found":{}}),
    );
    w.queue(
        201,
        json!({"added":{"movies":1},"not_found":{"shows":[{"ids":{"trakt":8}}]}}),
    );
    w.queue(
        200,
        json!({"deleted":{"movies":1},"not_found":{"movies":[]}}),
    );
    let out = upsert(
        &w,
        json!([
            {"externalId":key(MOVIE,8),"status":"WATCH_STATUS_PLAN_TO_WATCH","scoreNormalized":87},
            {"externalId":key(SHOW,8),"scoreNormalized":72},
            {"externalId":key(MOVIE,9),"clearScore":true}
        ]),
    )
    .await;
    assert_eq!(out["saved"][0]["scoreNormalized"], 90);
    assert!(out["saved"][0].get("clearScore").is_none());
    assert_eq!(out["saved"][1]["clearScore"], true);
    assert_eq!(out["saved"][1]["externalId"]["value"], "9");
    assert_eq!(out["failedExternalIds"], json!(["8"]));
    let calls = w.calls();
    assert_eq!(calls[3].path, "/sync/watchlist");
    assert_eq!(calls[4].path, "/sync/ratings");
    assert_eq!(calls[4].data["shows"][0]["rating"], 7);
    assert_eq!(calls[5].path, "/sync/ratings/remove");
    assert_eq!(calls[5].data, json!({"movies":[{"ids":{"trakt":9}}]}));
    assert!(
        calls[5]
            .timestamp
            .duration_since(calls[4].timestamp)
            .as_millis()
            >= 850
    );
}

#[tokio::test]
async fn deletes_remove_ratings_watchlist_and_history_only_after_acknowledgement() {
    let w = Wire::new().await;
    let input = json!({"externalIds":[key(MOVIE,4),key(SHOW,5)]});
    w.queue(503, json!({}));
    assert_eq!(
        w.library("DeleteRemoteEntries", input.clone()).await["code"],
        "unavailable"
    );
    assert_eq!(w.calls().len(), 1);
    for deleted in [
        json!({"movies":1,"shows":0}),
        json!({"movies":0,"shows":1}),
        json!({"episodes":7,"movies":1}),
    ] {
        w.queue(
            200,
            json!({"deleted":deleted,"not_found":{"shows":[],"movies":[]}}),
        );
    }
    let result = w.library("DeleteRemoteEntries", input).await;
    assert_eq!(result["deletedExternalIds"], json!(["4", "5"]));
    let calls = w.calls();
    assert_eq!(
        calls.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
        [
            "/sync/ratings/remove",
            "/sync/watchlist/remove",
            "/sync/history/remove"
        ]
    );
    assert!(
        calls.iter().all(
            |c| c.data == json!({"shows":[{"ids":{"trakt":5}}],"movies":[{"ids":{"trakt":4}}]})
        )
    );
}

#[tokio::test]
async fn history_is_chunked_by_episode_and_rejects_incomplete_acknowledgements() {
    let w = Wire::new().await;
    let episodes = (1..=101)
        .map(|n| json!({"seasonNumber":3,"episodeNumber":n}))
        .collect::<Vec<_>>();
    let entries = json!([{"externalId":key(SHOW,28),"watchedEpisodes":episodes,
        "progressCount":101,"status":"WATCH_STATUS_WATCHING"}]);
    history(&w, json!([]));
    w.queue(201, json!({"added":{"episodes":100},"not_found":{}}));
    w.queue(201, json!({"added":{"episodes":0},"not_found":{}}));
    assert_eq!(upsert(&w, entries).await["code"], "unavailable");
    let calls = w.calls();
    assert_eq!(
        calls[3].data["shows"][0]["seasons"][0]["episodes"]
            .as_array()
            .expect("chunk")
            .len(),
        100
    );
    assert_eq!(
        calls[4].data["shows"][0]["seasons"][0]["episodes"],
        json!([{"number":101}])
    );
}

#[tokio::test]
async fn aliases_are_resolved_before_the_history_diff_and_outages_never_trigger_blind_writes() {
    let w = Wire::new().await;
    let entry = json!([{"externalId":{"domain":MOVIE,"provider":"tmdb","value":"222"},"status":"WATCH_STATUS_COMPLETED"}]);
    w.queue(
        200,
        json!([{"type":"movie","movie":{"ids":{"trakt":12,"tmdb":222}}}]),
    );
    activity(&w);
    w.queue(503, json!({}));
    assert_eq!(upsert(&w, entry.clone()).await["code"], "unavailable");
    assert_eq!(w.calls().len(), 3);
    w.queue(
        200,
        json!([{"type":"movie","movie":{"ids":{"trakt":12,"tmdb":222}}}]),
    );
    history(&w, json!([movie(12)]));
    let result = upsert(&w, entry).await;
    assert_eq!(result["saved"][0]["remoteEntryId"], "12");
    let calls = w.calls();
    assert_eq!(calls[0].path, "/search/tmdb/222");
    assert!(calls.iter().all(|call| call.path != "/sync/history"));
}

#[tokio::test]
async fn absent_and_zero_scores_have_distinct_write_acknowledgements() {
    let w = Wire::new().await;
    history(&w, json!([movie(4)]));
    w.queue(200, json!({"deleted":{"movies":1},"not_found":{}}));
    let result = upsert(
        &w,
        json!([
            {"externalId":key(MOVIE,4),"status":"WATCH_STATUS_COMPLETED"},
            {"externalId":key(MOVIE,5),"scoreNormalized":0}
        ]),
    )
    .await;
    let saved = result["saved"].as_array().expect("saved entries");
    assert_eq!(saved.len(), 2);
    assert!(saved[0].get("clearScore").is_none());
    assert_eq!(saved[1]["clearScore"], true);
    assert!(saved[1].get("scoreNormalized").is_none());
    let calls = w.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[3].path, "/sync/ratings/remove");
    assert_eq!(calls[3].data, json!({"movies":[{"ids":{"trakt":5}}]}));
}
