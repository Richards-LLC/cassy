# cas-tui-test

A PTY-based testing framework for terminal applications in Rust.

## Features

- **PTY Runner** - Spawn terminal apps in a pseudo-terminal with fixed size, env, and locale
- **VT Parser** - Parse terminal escape sequences into a screen buffer
- **Input DSL** - Fluent builder for composing input sequences
- **Wait DSL** - Wait for text, regex patterns, or output stability

## Installation

Add to your `Cargo.toml`:

```toml
[dev-dependencies]
cas-tui-test = { path = "../crates/cas-tui-test" }
```

## Quick Start

```rust
use cas_tui_test::{PtyRunner, input, WaitExt, screen_with_size};
use std::time::Duration;

#[test]
fn test_my_tui_app() {
    // Spawn app in PTY
    let mut runner = PtyRunner::new();
    runner.spawn("my-tui-app", &[]).unwrap();

    // Wait for app to be ready
    runner.wait_for_text_timeout("Ready>", Duration::from_secs(5)).unwrap();

    // Send input
    input()
        .line("help")       // Type "help" and press Enter
        .wait_ms(100)       // Wait 100ms
        .execute(&mut runner)
        .unwrap();

    // Wait for response
    runner.wait_for_text("Available commands").unwrap();

    // Assert on output
    let output = runner.get_output();
    let text = screen_with_size(&output.as_str(), 80, 24).text();
    assert!(text.contains("help"));
    assert!(text.contains("quit"));
}
```

## API Reference

### PTY Runner

```rust
use cas_tui_test::{PtyRunner, PtyRunnerConfig, Key};

// Create with defaults (80x24 terminal)
let mut runner = PtyRunner::new();

// Create with custom config
let config = PtyRunnerConfig::with_size(120, 40)
    .env("MY_VAR", "value")
    .cwd("/some/path");
let mut runner = PtyRunner::with_config(config);

// Spawn a process
runner.spawn("program", &["arg1", "arg2"])?;

// Send input
runner.send_input("hello\n")?;
runner.send_key(Key::Enter)?;
runner.send_key(Key::CtrlC)?;

// Read output
let output = runner.read_available()?;
println!("{}", output.as_str());

// Get all captured output
let all_output = runner.get_output();

// Control process
runner.resize(100, 30)?;
runner.kill()?;
```

### Input DSL

```rust
use cas_tui_test::input;

let seq = input()
    .text("hello")          // Raw text
    .enter()                // Press Enter
    .line("command")        // Text + Enter
    .tab()                  // Tab key
    .escape()               // Escape key
    .ctrl_c()               // Ctrl+C
    .ctrl_d()               // Ctrl+D
    .up().down()            // Arrow keys
    .left().right()
    .wait_ms(100)           // Wait 100ms
    .key(Key::PageDown);    // Any key

// Execute on runner
seq.execute(&mut runner)?;
```

### Wait DSL

```rust
use cas_tui_test::{WaitExt, WaitConfig};
use std::time::Duration;

// Wait for text (5s default timeout)
runner.wait_for_text("expected")?;

// Wait with custom timeout
runner.wait_for_text_timeout("expected", Duration::from_secs(10))?;

// Wait for regex pattern
runner.wait_for_regex(r"value:\s+\d+")?;

// Wait for output to stabilize
runner.wait_stable()?;

// Custom wait config
let config = WaitConfig::with_timeout_ms(2000)
    .poll_interval(Duration::from_millis(10))
    .stable_duration(Duration::from_millis(50));
```

### VT Parser and Screen Buffer

```rust
use cas_tui_test::{VtParser, ScreenBuffer};

// Parse terminal output
let mut parser = VtParser::new(80, 24);
parser.process(output.as_bytes());

// Access parsed screen
let buffer = parser.buffer();
println!("Cursor at: {:?}", buffer.cursor_pos());
println!("Cell at (0,0): {:?}", buffer.cell(0, 0));
println!("Line 0: {:?}", buffer.line(0));

// Check for text
assert!(buffer.contains_text("expected"));
```

## Platform Support

- macOS (primary target)
- Linux (supported)
- Windows (not supported in v1)

## License

MIT
