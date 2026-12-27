use super::cli_test::cas_cmd;
use tempfile::TempDir;

#[test]
fn rust_init_installs_fallow_for_antigravity_in_both_output_modes() {
    for mode in ["--json", "--yes"] {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join(".test-home/.gemini")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();

        cas_cmd(root)
            .current_dir(root)
            .args(["init", mode, "--no-integrations"])
            .assert()
            .success();

        let skill = std::fs::read_to_string(root.join(".agents/skills/fallow/SKILL.md")).unwrap();
        assert!(skill.contains("cargo-fallow"), "{mode}");
    }
}
