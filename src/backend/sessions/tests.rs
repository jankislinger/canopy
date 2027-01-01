use super::*;
use std::collections::BTreeSet;
#[cfg(unix)]
use std::process::Command;

#[test]
fn names_distinguish_collisions_and_avoid_tmux_syntax() {
    let paths = [
        "/a/repo",
        "/b/repo",
        "/a/repo/services/api",
        "/a/repo/tools/api",
        "/a/my repo",
        "/a/my-repo",
        "/a/my.repo",
        "/a/my:repo",
        "/a/myére po",
    ];
    let names = paths.map(|p| Session::name_for_path(Path::new(p)));
    assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), paths.len());
    assert!(names.iter().all(|n| n.starts_with("canopy-")
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))));
}

#[cfg(unix)]
#[test]
fn aliases_share_a_session_name() {
    let dir = std::env::temp_dir().join(format!("canopy-alias-{}", std::process::id()));
    let project = dir.join("repo");
    let alias = dir.join("other");
    std::fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(&project, &alias).unwrap();
    assert_eq!(Session::name_for_path(&alias), Session::name_for_path(&project));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn open_host_window_uses_current_tmux_or_rex_session() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    const EXECUTABLE_ENV: &str = "CANOPY_TEST_HOST_WINDOW_EXECUTABLE";
    const PROJECT_ENV: &str = "CANOPY_TEST_HOST_WINDOW_PROJECT";
    const MULTIPLEXER_ENV: &str = "CANOPY_TEST_HOST_WINDOW_MULTIPLEXER";
    if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
        let project = PathBuf::from(std::env::var_os(PROJECT_ENV).unwrap());
        let multiplexer = match std::env::var(MULTIPLEXER_ENV).unwrap().as_str() {
            "tmux" => Multiplexer::Tmux,
            "rex" => Multiplexer::Rex,
            value => panic!("unexpected multiplexer {value}"),
        };
        SessionBackend::new_with_multiplexer(multiplexer, executable)
            .open_host_window(&project)
            .unwrap();
        return;
    }
    let temp = std::env::temp_dir().join(format!(
        "canopy-host-window-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    let project = temp.join("my-project");
    fs::create_dir_all(&project).unwrap();
    let executable = temp.join("multiplexer");
    let log = temp.join("commands.log");
    fs::write(&executable, format!("#!/bin/sh\nprintf '%s\\n' \"$*\" > '{}'\n", log.display()))
        .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    for multiplexer in ["tmux", "rex"] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(EXECUTABLE_ENV, &executable)
            .env(PROJECT_ENV, &project)
            .env(MULTIPLEXER_ENV, multiplexer)
            .env_remove("TMUX")
            .env_remove("REX_BLOCK");
        command.env(if multiplexer == "tmux" { "TMUX" } else { "REX_BLOCK" }, "host-context");
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let expected = if multiplexer == "tmux" {
            format!("new-window -n my-project -c {}", project.display())
        } else {
            format!("window new my-project -c {}", project.display())
        };
        assert_eq!(fs::read_to_string(&log).unwrap().trim(), expected);
    }
    fs::remove_dir_all(temp).unwrap();
}
