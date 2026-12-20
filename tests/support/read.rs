use super::*;

#[tokio::test]
async fn real_progress_and_all_paged_collections_are_merged_by_id() {
    let w = Wire::new().await;
    activity(&w);
    let row = watched();
    let id = row[0]["show"]["ids"]["trakt"]
        .as_u64()
        .expect("provider id");
    w.page(row.clone(), 1, 2, 2);
    let mut complete = row;
    complete[0]["show"]["ids"]["trakt"] = json!(id + 1);
    complete[0]["show"]["aired_episodes"] = json!(3);
    complete[0]["seasons"]
        .as_array_mut()
        .expect("seasons")
        .push(json!({"number":0,"episodes":[{"number":1,"plays":2}]}));
    w.page(complete, 2, 2, 2);
    for i in [1, 2] {
        w.page(
            json!([{"type":"show","listed_at":STAMP,"show":{"ids":{"trakt":id+1+i}}}]),
            i as usize,
            2,
            2,
        );
    }
    for i in [1, 2] {
        w.page(
            json!([{"type":"show","rated_at":STAMP,"rating":i+7,"show":{"ids":{"trakt":id+i-1}}}]),
            i as usize,
            2,
            2,
        );
    }
    activity(&w);
    let out = w.library("ListRemoteEntries", json!({"domain":SHOW})).await;
    let entries = out["entries"].as_array().expect("all entries");
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["status"], "WATCH_STATUS_WATCHING");
    assert_eq!(entries[0]["progressCount"], 3);
    assert_eq!(entries[0]["scoreNormalized"], 80);
    assert_eq!(entries[1]["scoreNormalized"], 90);
    assert!(entries[1].get("clearScore").is_none());
    assert_eq!(entries[2]["clearScore"], true);
    assert_eq!(entries[1]["status"], "WATCH_STATUS_COMPLETED");
    assert_eq!(entries[1]["progressCount"], 3);
    assert_eq!(
        entries[1]["watchedEpisodes"][0]["kind"],
        "EPISODE_KIND_SPECIAL"
    );
    assert_eq!(entries[2]["status"], "WATCH_STATUS_PLAN_TO_WATCH");
    assert_eq!(out["watermark"], STAMP);
    let calls = w.calls();
    for (i, path) in ["watched", "watchlist", "ratings"].into_iter().enumerate() {
        for page in [1, 2] {
            let request = &calls[2 * i + page];
            assert_eq!(request.path, format!("/sync/{path}/shows"));
            assert_eq!(request.query["limit"], "250");
            assert_eq!(request.query["page"], page.to_string());
            if path == "watched" {
                assert_eq!(request.query["extended"], "progress");
            }
        }
    }
}

fn batch(w: &Wire, count: u64) {
    activity(w);
    let movies = (1..=count).map(movie).collect::<Vec<_>>();
    if count > 250 {
        w.page(json!(&movies[..250]), 1, 2, count as usize);
        w.page(json!(&movies[250..]), 2, 2, count as usize);
    } else {
        w.page(json!(movies), 1, 1, count as usize);
    }
    w.queue(200, json!([]));
    w.queue(200, json!([]));
    activity(w);
}

#[tokio::test]
async fn snapshot_paging_restarts_and_changes_allow_remote_deletion_diffing() {
    let mut w = Wire::new().await;
    batch(&w, 251);
    let first = w.delta(MOVIE, "", "").await;
    assert_eq!(first["isFullSnapshot"], true);
    assert_eq!(first["upserted"].as_array().expect("first page").len(), 250);
    assert!(first.get("nextCursor").is_none());
    let next = first["nextPageToken"].as_str().expect("token");
    w.restart().await;
    batch(&w, 251);
    let last = w.delta(MOVIE, "", next).await;
    assert_eq!(last["upserted"][0]["externalId"]["value"], "251");
    assert_eq!(last["nextCursor"], STAMP);
    assert!(last.get("nextPageToken").is_none());
    batch(&w, 1);
    let newer = w.delta(MOVIE, STAMP, "").await;
    assert_eq!(newer["upserted"].as_array().expect("snapshot").len(), 1);
    assert_eq!(newer["isFullSnapshot"], true);
    batch(&w, 1);
    assert_eq!(w.delta(MOVIE, "", next).await["code"], "aborted");
    batch(&w, 251);
    let foreign = w
        .rpc(
            "ListRemoteDelta",
            json!({"domain":MOVIE,"pageToken":next,"auth":{"accessToken":"bob"}}),
        )
        .await;
    assert_eq!(foreign["code"], "aborted");
    assert!(w.calls().last().is_some_and(|call| call.profile == "b"));
}

#[tokio::test]
async fn headerless_collections_run_to_empty_and_standalone_ratings_do_not_create_plays() {
    let w = Wire::new().await;
    activity(&w);
    w.queue(200, json!([movie(5)]));
    w.queue(200, json!([]));
    w.queue(200, json!([]));
    w.queue(
        200,
        json!([{"rated_at":STAMP,"movie":{"ids":{"trakt":7}},"rating":10,"type":"movie"}]),
    );
    w.queue(200, json!([]));
    activity(&w);
    let snapshot = w.delta(MOVIE, "", "").await;
    assert_eq!(snapshot["upserted"][0]["status"], "WATCH_STATUS_COMPLETED");
    assert_eq!(snapshot["upserted"][1]["scoreNormalized"], 100);
    assert!(snapshot["upserted"][1].get("status").is_none());
    let calls = w.calls();
    assert_eq!(calls[2].query["page"], "2");
    assert_eq!(calls[5].query["page"], "2");
}

#[tokio::test]
async fn partial_pages_changes_and_malformed_responses_never_emit_a_cursor() {
    let w = Wire::new().await;
    activity(&w);
    w.page(json!([movie(5)]), 1, 2, 2);
    w.queue(503, json!({}));
    assert_eq!(w.delta(MOVIE, "", "").await["code"], "unavailable");
    activity(&w);
    w.page(json!([movie(5)]), 1, 2, 2);
    w.page(json!([]), 2, 2, 2);
    assert_eq!(w.delta(MOVIE, "", "").await["code"], "unavailable");
    activity(&w);
    w.page(json!([movie(5)]), 1, 1, 1);
    w.queue(200, json!([]));
    w.queue(429, json!({}));
    assert_eq!(w.delta(MOVIE, "", "").await["code"], "resource_exhausted");
    activity(&w);
    w.queue(
        200,
        json!([{"show":{"ids":{"trakt":4}},"plays":1,"last_watched_at":STAMP}]),
    );
    w.queue(200, json!([]));
    assert_eq!(w.delta(SHOW, "", "").await["code"], "unavailable");
    activity(&w);
    for _ in 0..3 {
        w.queue(200, json!([]));
    }
    w.queue(200, json!({"all":"2026-07-04T00:00:00Z"}));
    assert_eq!(w.delta(MOVIE, "", "").await["code"], "aborted");
    batch(&w, 0);
    let fresh = w.delta(MOVIE, STAMP, "").await;
    assert_eq!(fresh["isFullSnapshot"], true);
    assert_eq!(fresh["nextCursor"], STAMP);
    assert!(!w.calls().is_empty());
}

#[tokio::test]
async fn a_missing_rating_is_only_authoritative_after_all_pages_and_a_stable_watermark() {
    let w = Wire::new().await;
    let rated =
        |id: u64| json!({"rated_at":STAMP,"movie":{"ids":{"trakt":id}},"type":"movie","rating":7});
    for pass in 0..3 {
        activity(&w);
        w.page(json!([movie(12)]), 1, 1, 1);
        w.queue(200, json!([]));
        match pass {
            0 => {
                w.page(json!([rated(10)]), 1, 2, 2);
                w.page(json!([rated(12)]), 2, 2, 2);
                activity(&w);
            }
            1 => {
                w.page(json!([rated(10)]), 1, 2, 2);
                w.queue(503, json!({}));
            }
            _ => {
                w.page(json!([rated(10)]), 1, 1, 1);
                activity(&w);
            }
        }
        let result = w.delta(MOVIE, "", "").await;
        match pass {
            0 => {
                assert_eq!(result["upserted"][1]["scoreNormalized"], 70);
                assert!(result["upserted"][1].get("clearScore").is_none());
            }
            1 => {
                assert_eq!(result["code"], "unavailable");
                assert!(result.get("upserted").is_none() && result.get("nextCursor").is_none());
            }
            _ => {
                let unrated = &result["upserted"][1];
                assert_eq!(unrated["externalId"]["value"], "12");
                assert_eq!(unrated["clearScore"], true);
                assert!(unrated.get("scoreNormalized").is_none());
                assert_eq!(result["upserted"][0]["scoreNormalized"], 70);
                assert!(result["upserted"][0].get("clearScore").is_none());
            }
        }
        assert!(w.calls().iter().all(|call| call.profile == "a"));
    }
}
