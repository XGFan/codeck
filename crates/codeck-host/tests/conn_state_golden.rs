//! The Connect state as the Host sends it to its clients (`connect-state-event`, `connect_states`), pinned in
//! `ios/Tests/Fixtures/conn-state.json`: the iPhone app's tests decode the same file, so a change on either side
//! fails a test. `UPDATE_GOLDEN=1 cargo test -p codeck-host --test conn_state_golden` rewrites it.
//! The same events go through the window's `conn.ts` (`state/hostParity.test.ts`): both must agree.
//! Alone in its test binary: notice ids count from 1 per process.

use std::path::PathBuf;

use codeck_host::connect::state::ConnState;
use serde_json::Value;

fn events() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/conn-events.json")).unwrap()
}

#[test]
fn conn_state_matches_the_ios_fixture() {
    let mut s = ConnState::new("c1", Some("h1".into()));
    for e in events() {
        s.apply(&e);
    }
    let got = serde_json::to_string_pretty(&s).unwrap() + "\n";

    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ios/Tests/Fixtures/conn-state.json");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want =
        std::fs::read_to_string(&path).expect("run with UPDATE_GOLDEN=1 to create the fixture");
    assert_eq!(
        got, want,
        "the Connect state changed: update the iOS app, then UPDATE_GOLDEN=1"
    );
}
