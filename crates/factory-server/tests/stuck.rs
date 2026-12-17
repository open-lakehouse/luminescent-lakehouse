//! A reconciler pass that awaits a call that never returns (a request whose
//! reply the network lost, #415): the call fails after its timeout, the pass
//! after its own, the loop goes on ticking, and the watchdog tells when it
//! doesn't.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use factory_proto::workgraph::v1 as wg;
use factory_server::bounded::BoundedDriver;
use factory_server::reconciler::{Stall, Watchdog};

mod common;

use common::*;

/// A task executing, its implementer `sess-1` running its first turn, as
/// reconciler `r1` left it; and the task.
async fn running(w: &World) -> (String, String) {
    let f = &w.factory;
    let root = plan(f).await;
    let t = add_task(f, &root, "Build it", REPO).await;
    execute(f, &root).await;
    let r = w.reconciler("r1");
    r.pass().await.unwrap();
    w.driver.turn("sess-1");
    r.pass().await.unwrap();
    assert_eq!(
        run_of(f, &root, &t).await.state.as_known(),
        Some(wg::RunState::RUN_STATE_WORKING)
    );
    (root, t)
}

/// Omnigent stops answering session polls: with the driver bounded, a pass
/// takes the timeout per call instead of forever, and carries on once
/// Omnigent answers again.
#[tokio::test(start_paused = true)]
async fn a_call_that_never_returns_fails_after_its_timeout() {
    let w = World::new().await;
    let (root, t) = running(&w).await;
    let gate = w.driver.hold_polls();
    let timeout = Duration::from_secs(30);
    // A restarted process (same holder, so it keeps the lease) reads every
    // session's snapshot on its first pass.
    let r = w.reconciler_on(
        "r1",
        Arc::new(BoundedDriver::new(w.driver.clone(), timeout)),
        |_| {},
    );
    let started = tokio::time::Instant::now();
    r.pass().await.unwrap();
    let took = started.elapsed();
    assert!(took >= timeout, "the poll was held: {took:?}");
    assert!(took < timeout * 3, "{took:?}");

    gate.release();
    let before = run_of(&w.factory, &root, &t).await;
    w.at(w.clock.load(std::sync::atomic::Ordering::SeqCst) + 10);
    r.pass().await.unwrap();
    let after = run_of(&w.factory, &root, &t).await;
    assert_eq!(
        after.state.as_known(),
        Some(wg::RunState::RUN_STATE_WORKING)
    );
    assert_eq!(after.lease_holder, "r1");
    assert!(
        after.lease_expiry.as_option().map(|t| t.seconds)
            > before.lease_expiry.as_option().map(|t| t.seconds),
        "the lease is renewed"
    );
}

/// What a test's watchdog saw.
#[derive(Default)]
struct Seen {
    stalls: Vec<Stall>,
    recoveries: Vec<Stall>,
}

fn watching(after: Duration) -> (Arc<Mutex<Seen>>, Watchdog) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (stalls, recoveries) = (seen.clone(), seen.clone());
    let watchdog = Watchdog {
        after,
        on_stall: Box::new(move |s| stalls.lock().unwrap().stalls.push(s)),
        on_recover: Box::new(move |s| recoveries.lock().unwrap().recoveries.push(s)),
    };
    (seen, watchdog)
}

/// Wait (in the test's paused time) until `done`, for at most `limit`.
async fn until(limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + limit;
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "gave up after {limit:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// With nothing bounding the driver, a pass stuck on a poll is abandoned
/// after the pass timeout and the loop runs the next. The watchdog tells
/// of the stall while it lasts, and of the recovery.
#[tokio::test(start_paused = true)]
async fn a_stuck_pass_is_abandoned_and_the_watchdog_tells() {
    let w = World::new().await;
    running(&w).await;
    let gate = w.driver.hold_polls();
    let r = Arc::new(w.reconciler_with("r1", |c| {
        c.tick = Duration::from_secs(1);
        c.pass_timeout = Duration::from_secs(20);
    }));
    let heartbeat = r.heartbeat().clone();
    // Shorter than the pass timeout, so the stuck pass is a stall.
    let (seen, watchdog) = watching(Duration::from_secs(5));
    let task = r.spawn_watched(watchdog);

    until(Duration::from_secs(10), || {
        !seen.lock().unwrap().stalls.is_empty()
    })
    .await;
    let stall = seen.lock().unwrap().stalls[0];
    assert_eq!(stall.passes, 0, "the first pass is stuck");
    assert!(!stall.stopped);
    assert!(stall.since >= Duration::from_secs(5), "{stall:?}");

    // The pass timeout abandons it, and the loop goes on: still stuck on
    // the held poll, but passing, so the watchdog sees it recover.
    until(Duration::from_secs(30), || {
        !seen.lock().unwrap().recoveries.is_empty()
    })
    .await;
    assert!(heartbeat.passes() >= 1);
    assert_eq!(seen.lock().unwrap().stalls.len(), 1, "told once");

    // Omnigent answers again: passes take a tick.
    gate.release();
    let passes = heartbeat.passes();
    until(Duration::from_secs(60), || heartbeat.passes() >= passes + 3).await;
    task.abort();
}
