use super::super::added_comments::tests::park_notes_of;

const GEAR: &str = "crates/widget/src/gear.rs";
const SPEC: &str = "hub-web/e2e/journeys/seat.journey.ts";
const HELPER: &str = "hub-web/e2e/journeys/seat.ts";
const SLEEP: &str = "await page.waitForTimeout(500);\n";
const TWO: &str = "await page.waitForTimeout(100); await page.waitForTimeout(200);\n";

#[tokio::test]
async fn park_counts_each_sleep_added_to_a_journey_spec_and_still_parks() {
    let gear = "pub fn turn() { let _ = 2; }\n";
    for (case, path, text, calls) in [
        ("journey_spec", SPEC, SLEEP, 1),
        ("two_calls_on_one_line", SPEC, TWO, 2),
        ("helper_file", HELPER, SLEEP, 0),
    ] {
        let notes = park_notes_of(&[(GEAR, gear), (path, text)]).await;
        let listed = calls > 0;
        assert_eq!(notes.matches("[G-180]").count(), usize::from(listed), "{case}: {notes}");
        assert_eq!(notes.contains(&format!("adds {calls} fixed sleep(s)")), listed, "{case}: {notes}");
        assert_eq!(notes.contains(&format!("- {path}:1")), listed, "{case}: {notes}");
    }
}
