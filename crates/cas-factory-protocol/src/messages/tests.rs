#[cfg(test)]
mod cases {
    use crate::messages::*;

    #[test]
    fn test_terminal_snapshot_empty() {
        let snapshot = TerminalSnapshot::empty(80, 24);
        assert_eq!(snapshot.cells.len(), 80 * 24);
        assert_eq!(snapshot.cols, 80);
        assert_eq!(snapshot.rows, 24);
    }

    #[test]
    fn test_style_run_helpers() {
        let run = StyleRun::new("test");
        assert_eq!(run.text, "test");
        assert_eq!(run.fg, (204, 204, 204));
        assert_eq!(run.bg, (0, 0, 0));
        assert_eq!(run.flags, 0);

        let styled =
            StyleRun::with_style("bold", (255, 0, 0), (0, 0, 255), STYLE_BOLD | STYLE_ITALIC);
        assert_eq!(styled.text, "bold");
        assert_eq!(styled.fg, (255, 0, 0));
        assert_eq!(styled.bg, (0, 0, 255));
        assert_eq!(styled.flags, STYLE_BOLD | STYLE_ITALIC);
    }

    #[test]
    fn test_row_data_serde() {
        let row = RowData {
            row: 5,
            runs: vec![
                StyleRun::new("prefix: "),
                StyleRun::with_style("error", (255, 0, 0), (0, 0, 0), 0),
            ],
        };
        // pin: independent protocol fixture catches renamed tags/fields and decode drift.
        let fixture = serde_json::json!({
          "row": 5,
          "runs": [
            {
              "text": "prefix: ",
              "fg": [
                204,
                204,
                204
              ],
              "bg": [
                0,
                0,
                0
              ],
              "flags": 0
            },
            {
              "text": "error",
              "fg": [
                255,
                0,
                0
              ],
              "bg": [
                0,
                0,
                0
              ],
              "flags": 0
            }
          ]
        });
        assert_eq!(serde_json::to_value(&row).unwrap(), fixture);
        assert_eq!(serde_json::from_value::<RowData>(fixture).unwrap(), row);
    }

    #[test]
    fn test_cache_row_serde() {
        let cache_row = CacheRow {
            screen_row: 100,
            text: "Hello, scrollback!".to_string(),
            style_runs: vec![
                StyleRun::new("Hello, "),
                StyleRun::with_style("scrollback", (0, 255, 0), (0, 0, 0), STYLE_BOLD),
                StyleRun::new("!"),
            ],
        };
        // pin: independent protocol fixture catches renamed tags/fields and decode drift.
        let fixture = serde_json::json!({
          "screen_row": 100,
          "text": "Hello, scrollback!",
          "style_runs": [
            {
              "text": "Hello, ",
              "fg": [
                204,
                204,
                204
              ],
              "bg": [
                0,
                0,
                0
              ],
              "flags": 0
            },
            {
              "text": "scrollback",
              "fg": [
                0,
                255,
                0
              ],
              "bg": [
                0,
                0,
                0
              ],
              "flags": 1
            },
            {
              "text": "!",
              "fg": [
                204,
                204,
                204
              ],
              "bg": [
                0,
                0,
                0
              ],
              "flags": 0
            }
          ]
        });
        assert_eq!(serde_json::to_value(&cache_row).unwrap(), fixture);
        assert_eq!(
            serde_json::from_value::<CacheRow>(fixture).unwrap(),
            cache_row
        );
    }
}
