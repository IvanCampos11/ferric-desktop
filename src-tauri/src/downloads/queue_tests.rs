//! The queue's pause/resume behaviour.

use super::*;

fn v(id: &str) -> Version {
    serde_json::from_value(
        serde_json::json!({ "id": id, "platform": "linux", "channel": "stable" }),
    )
    .unwrap()
}

fn req(game: &str) -> Request {
    Request {
        game: serde_json::from_value(serde_json::json!({ "id": game })).unwrap(),
        target: v("v1"),
        verify: false,
        pin: false,
        auto: false,
    }
}

#[tokio::test]
async fn pause_all_requeues_the_active_job() {
    let d = Downloads::default();
    d.enqueue(req("a")).unwrap();
    d.enqueue(req("b")).unwrap();
    let (first, cancel, _) = d.next().await;
    assert_eq!(first.game.id, "a");

    d.pause_all();
    assert!(cancel.is_cancelled());
    d.finish(true);
    let view = d.snapshot();
    assert!(view.paused && view.active.is_none());
    let queued: Vec<_> = view.queued.iter().map(|q| q.game_id.as_str()).collect();
    assert_eq!(queued, ["a", "b"], "the paused job goes back to the front");

    // Nothing starts while paused.
    let waiting = tokio::time::timeout(Duration::from_millis(50), d.next()).await;
    assert!(waiting.is_err());

    d.resume_all();
    let (next, _, _) = d.next().await;
    assert_eq!(next.game.id, "a");
}

#[tokio::test]
async fn cancelling_a_paused_job_drops_it() {
    let d = Downloads::default();
    d.enqueue(req("a")).unwrap();
    let _ = d.next().await;
    d.pause_all();
    assert!(d.cancel("a"));
    d.finish(true);
    assert!(d.snapshot().queued.is_empty());
}

#[tokio::test]
async fn a_job_that_finished_anyway_is_not_requeued() {
    let d = Downloads::default();
    d.enqueue(req("a")).unwrap();
    let _ = d.next().await;
    d.pause_all();
    d.finish(false);
    assert!(d.snapshot().queued.is_empty());
}
