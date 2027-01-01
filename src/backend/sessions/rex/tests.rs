#![cfg(unix)]

use super::*;
use crate::backend::sessions::Multiplexer;
use std::process::Command;

#[test]
fn rex_lists_sessions_windows_and_attached_app_clients() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let temp = std::env::temp_dir().join(format!(
        "canopy-rex-list-test-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("rex");
    fs::write(
            &executable,
            r#"#!/bin/sh
case "$1 $2" in
"session ls")
  printf '{"sessions":[{"session_id":"session:1","label":"project"},{"session_id":"session:2","label":"other"}]}\n'
  ;;
"client ls")
  printf '{"clients":[{"info":{"kind":"app"},"session_ids":["session:1"]},{"info":{"kind":"cli"},"session_ids":["session:1","session:2"]}]}\n'
  ;;
"window ls")
  if [ "$4" = "session:1" ]; then
    printf '{"active_window_id":"window:b","windows":[{"window_id":"window:a","label":"editor","focused_block_id":"block:1","layers":[{"blocks":[{"block_id":"block:1","label":"nvim"}]}]},{"window_id":"window:b","label":"agent","focused_block_id":"block:3","layers":[{"blocks":[{"block_id":"block:2","label":"sh"},{"block_id":"block:3","label":"codex"}]}]}]}\n'
  else
    printf '{"active_window_id":"window:c","windows":[{"window_id":"window:c","label":"terminal","layers":[{"blocks":[{"block_id":"block:4","label":"zsh"}]}]}]}\n'
  fi
  ;;
*) exit 1 ;;
esac
"#,
        )
        .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let sessions =
        SessionBackend::new_with_multiplexer(Multiplexer::Rex, executable).list().unwrap();
    fs::remove_dir_all(temp).unwrap();

    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].name, "project");
    assert_eq!(sessions[0].attached_clients, 1);
    assert_eq!(sessions[0].windows.len(), 2);
    assert_eq!(sessions[0].windows[0].index, 1);
    assert_eq!(sessions[0].windows[0].name, "editor");
    assert!(!sessions[0].windows[0].active);
    assert_eq!(sessions[0].windows[0].pane_count, 1);
    assert_eq!(sessions[0].windows[0].command, "nvim");
    assert_eq!(sessions[0].windows[1].index, 2);
    assert_eq!(sessions[0].windows[1].name, "agent");
    assert!(sessions[0].windows[1].active);
    assert_eq!(sessions[0].windows[1].pane_count, 2);
    assert_eq!(sessions[0].windows[1].command, "codex");

    assert_eq!(sessions[1].name, "other");
    assert_eq!(sessions[1].attached_clients, 0);
    assert_eq!(sessions[1].windows[0].index, 1);
    assert!(sessions[1].windows[0].active);
}

#[test]
fn rex_create_switch_stop_and_prepare_host_session() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    const EXECUTABLE_ENV: &str = "CANOPY_TEST_REX_EXECUTABLE";
    const PROJECT_ENV: &str = "CANOPY_TEST_REX_PROJECT";
    if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
        let project = PathBuf::from(std::env::var_os(PROJECT_ENV).unwrap());
        let backend = SessionBackend::new_with_multiplexer(Multiplexer::Rex, executable);
        let created = backend.create(&project, "nvim", "codex").unwrap();
        assert!(created.errors.is_empty(), "{:?}", created.errors);
        backend.switch_to(&created.name, "session:abc", None).unwrap();
        backend.switch_to(&created.name, "session:abc", Some("window:2")).unwrap();
        backend.stop(&created.name, "session:abc").unwrap();
        backend.prepare_host_session().unwrap();
        return;
    }
    let temp = std::env::temp_dir().join(format!(
        "canopy-rex-ops-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    let project = temp.join("my-repo");
    fs::create_dir_all(project.join(".git")).unwrap();
    let executable = temp.join("rex");
    let log = temp.join("commands.log");
    let created_flag = temp.join("created");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$1 $2" in
"session ls")
  if [ -f '{created_flag}' ]; then
    printf '{{"sessions":[{{"session_id":"session:abc","label":"{name}"}}]}}\n'
  else
    printf '{{"sessions":[]}}\n'
  fi
  ;;
"session new")
  touch '{created_flag}'
  printf '{{"session_id":"session:abc"}}\n'
  ;;
"session kill")
  rm -f '{created_flag}'
  ;;
"window new"|"window focus"|"do session.select"|"window rename"|"session rename")
  ;;
*) exit 1 ;;
esac
"#,
            log = log.display(),
            created_flag = created_flag.display(),
            name = Session::name_for_path(&project),
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env("REX_BLOCK", "block:host")
        .env_remove("TMUX")
        .env(EXECUTABLE_ENV, &executable)
        .env(PROJECT_ENV, &project)
        .output()
        .unwrap();
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    fs::remove_dir_all(temp).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        recorded.lines().any(|line| line.starts_with("session new canopy-my-repo-")
            && line.contains(" --window editor"))
    );
    assert!(recorded.lines().any(|line| line.starts_with("window new -s session:abc agent")));
    assert!(recorded.lines().any(|line| line.starts_with("window new -s session:abc terminal")));
    assert!(recorded.lines().any(|line| line.starts_with("window new -s session:abc git")));
    assert!(recorded.lines().any(|line| line == "window focus -s session:abc 1"));
    assert!(recorded.lines().any(|line| line == "do session.select session_id=session:abc"));
    assert!(
        recorded
            .lines()
            .any(|line| line == "do session.select session_id=session:abc window_id=window:2")
    );
    assert!(recorded.lines().any(|line| line == "session kill session:abc"));
    assert!(recorded.lines().any(|line| line == "window rename canopy"));
}

#[test]
fn rex_stop_retries_a_transient_kill_failure_and_verifies_the_session_is_gone() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let temp = std::env::temp_dir().join(format!(
        "canopy-rex-stop-retry-test-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("rex");
    let killed = temp.join("killed");
    let attempts = temp.join("attempts");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
"session ls")
  if [ -f '{killed}' ]; then
    printf '{{"sessions":[]}}\n'
  else
    printf '{{"sessions":[{{"session_id":"session:abc","label":"my-repo"}}]}}\n'
  fi
  ;;
"session kill")
  count=$(cat '{attempts}' 2>/dev/null || echo 0)
  count=$((count + 1))
  printf '%s' "$count" > '{attempts}'
  if [ "$count" -lt 2 ]; then
    echo 'transient failure' >&2
    exit 1
  fi
  touch '{killed}'
  ;;
*) exit 1 ;;
esac
"#,
            killed = killed.display(),
            attempts = attempts.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let backend = SessionBackend::new_with_multiplexer(Multiplexer::Rex, &executable);
    backend.stop("my-repo", "session:abc").unwrap();
    assert_eq!(fs::read_to_string(&attempts).unwrap(), "2");

    // A kill that always fails must surface an error after every retry.
    let always = temp.join("rex-always-fails");
    fs::write(
        &always,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
"session ls")
  printf '{{"sessions":[{{"session_id":"session:abc","label":"my-repo"}}]}}\n'
  ;;
"session kill")
  count=$(cat '{attempts}' 2>/dev/null || echo 0)
  printf '%s' $((count + 1)) > '{attempts}'
  echo 'still failing' >&2
  exit 1
  ;;
*) exit 1 ;;
esac
"#,
            attempts = attempts.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&always, fs::Permissions::from_mode(0o755)).unwrap();
    let failing = SessionBackend::new_with_multiplexer(Multiplexer::Rex, &always);
    assert!(matches!(failing.stop("my-repo", "session:abc"), Err(SessionError::Command(_))));
    // Two attempts above plus three retries here.
    assert_eq!(fs::read_to_string(&attempts).unwrap(), "5");
    fs::remove_dir_all(temp).unwrap();
}
