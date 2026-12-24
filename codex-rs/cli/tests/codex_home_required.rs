//! WitLex (D363): without `CODEX_HOME` the engine stops before it touches any folder, and never uses `~/.codex`.
#![cfg(unix)]

use anyhow::Result;
use codex_exec_server::CODEX_ARG0_EXEC_HELPER_ARG1;
use codex_exec_server::CODEX_FS_HELPER_ARG1;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::path::Path;
use std::path::PathBuf;
use tempfile::TempDir;

/// The engine's program with an empty made-up `HOME` and no `CODEX_HOME`.
fn without_codex_home(program: impl AsRef<Path>, home: &TempDir) -> assert_cmd::Command {
    let mut command = assert_cmd::Command::new(program.as_ref());
    command
        .env_remove("CODEX_HOME")
        .env("HOME", home.path())
        .current_dir(home.path());
    command
}

fn entries(home: &TempDir) -> Result<Vec<PathBuf>> {
    std::fs::read_dir(home.path())?
        .map(|entry| Ok(entry?.path()))
        .collect()
}

#[test]
fn the_engine_stops_and_leaves_the_home_folder_empty() -> Result<()> {
    let codex = codex_utils_cargo_bin::cargo_bin("codex")?;
    for args in [
        vec!["app-server"],
        vec!["mcp-server"],
        vec!["features", "list"],
        vec!["--codex-run-as-sandbox-launcher"],
        vec!["--version"],
    ] {
        let home = TempDir::new()?;
        let output = without_codex_home(&codex, &home).args(&args).output()?;
        assert_eq!(
            (
                output.status.code(),
                String::from_utf8(output.stdout)?.as_str(),
                String::from_utf8(output.stderr)?.as_str(),
                entries(&home)?,
            ),
            (
                Some(1),
                "",
                "Error: CODEX_HOME is not set. WitLex's engine doesn't use another program's folder; set CODEX_HOME to a folder of its own.\n",
                Vec::new(),
            ),
            "{args:?}"
        );
    }
    Ok(())
}

#[test]
fn the_helpers_work_without_codex_home() -> Result<()> {
    let codex = codex_utils_cargo_bin::cargo_bin("codex")?;
    let home = TempDir::new()?;
    let work = TempDir::new()?;
    let work_path = work.path().canonicalize()?;
    let file = work_path.join("a.txt");

    // `apply_patch` by its argument, then by its name.
    without_codex_home(&codex, &home)
        .current_dir(&work_path)
        .args([
            "--codex-run-as-apply-patch",
            "*** Begin Patch\n*** Add File: a.txt\n+one\n*** End Patch",
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&file)?, "one\n");
    let alias = work_path.join("apply_patch");
    std::os::unix::fs::symlink(&codex, &alias)?;
    without_codex_home(&alias, &home)
        .current_dir(&work_path)
        .arg("*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+two\n*** End Patch")
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&file)?, "two\n");

    without_codex_home(&codex, &home)
        .args([
            CODEX_ARG0_EXEC_HELPER_ARG1,
            "sh",
            "/bin/sh",
            "-c",
            "echo ran",
        ])
        .assert()
        .success()
        .stdout("ran\n");

    let request = json!({
        "operation": "fs/readFile",
        "params": { "path": url::Url::from_file_path(&file).expect("file URL"), "sandbox": null },
    });
    without_codex_home(&codex, &home)
        .arg(CODEX_FS_HELPER_ARG1)
        .write_stdin(request.to_string())
        .assert()
        .success()
        .stdout(predicates::str::contains("dHdvCg=="));

    assert_eq!(entries(&home)?, Vec::<PathBuf>::new());
    Ok(())
}
