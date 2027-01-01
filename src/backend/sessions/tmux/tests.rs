use super::*;
use std::path::PathBuf;
#[cfg(unix)]
use std::{process::Command, time::Duration};

#[test]
fn parses_session_listing() {
    let sessions = Session::parse_listing(
        "$1\teditor\teditor\t1\t/home/jan/project\n$2\tidle\tidle\t0\t/home/jan/other\n",
    )
    .unwrap();
    assert_eq!(
        sessions,
        vec![
            Session {
                id: "$1".into(),
                name: "editor".into(),
                attached_clients: 1,
                working_directory: "/home/jan/project".into(),
                windows: Vec::new(),
            },
            Session {
                id: "$2".into(),
                name: "idle".into(),
                attached_clients: 0,
                working_directory: "/home/jan/other".into(),
                windows: Vec::new(),
            }
        ]
    );
}
#[test]
fn rejects_malformed_session_listing() {
    assert!(matches!(Session::parse_listing("broken"), Err(SessionError::InvalidListing(_))));
}

#[test]
fn parses_window_index_and_active_pane_details() {
    let (session, window) =
        Window::parse_line("project\t12\t@42\t1\t3\tnvim\teditor\t/home/jan/my project").unwrap();
    assert_eq!(session, "project");
    assert_eq!(window.index, 12);
    assert_eq!(window.id, "@42");
    assert!(window.active);
    assert_eq!(window.pane_count, 3);
    assert_eq!(window.command, "nvim");
    assert_eq!(window.name, "editor");
    assert_eq!(window.working_directory, PathBuf::from("/home/jan/my project"));
}

#[test]
fn rejects_malformed_window_listing() {
    for line in [
        "broken",
        "project\tx\t@1\t1\t2\tsh\tterminal\t/tmp",
        "project\t0\t@1\t2\t2\tsh\tterminal\t/tmp",
    ] {
        assert!(matches!(Window::parse_line(line), Err(SessionError::InvalidListing(_))));
    }
}

#[cfg(unix)]
#[test]
fn switch_to_preserves_the_active_window() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    // Run with a private environment rather than mutating TMUX while other
    // tests run concurrently. The fake executable rejects window targets.
    const EXECUTABLE_ENV: &str = "CANOPY_TEST_SESSION_SWITCH_EXECUTABLE";
    if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
        SessionBackend::new(executable).switch_to("project", "$7", None).unwrap();
        return;
    }
    let temp = std::env::temp_dir().join(format!(
        "canopy-switch-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("tmux");
    fs::write(&executable, "#!/bin/sh\nif [ \"$1\" = list-sessions ]; then printf '$7\\tproject\\tproject\\t0\\t/tmp\\n'; exit; fi\n[ \"$#\" = 3 ] && [ \"$1\" = switch-client ] && [ \"$2\" = -t ] && [ \"$3\" = '$7' ]\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env("TMUX", "/tmp/canopy-test-socket,1,0")
        .env(EXECUTABLE_ENV, &executable)
        .output()
        .unwrap();
    fs::remove_dir_all(temp).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn lists_and_sorts_windows_in_their_own_sessions() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let temp = std::env::temp_dir().join(format!(
        "canopy-windows-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("tmux");
    fs::write(&executable, concat!(
            "#!/bin/sh\ncase \"$1\" in\n",
            "list-sessions) printf '$1\\tproject\\tproject\\t1\\t/tmp/project\\n$2\\tother\\tother\\t0\\t/tmp/other\\n' ;;\n",
            "list-windows) [ \"$2\" = -a ] || exit 1\n",
            "printf 'project\\t3\\t@2\\t0\\t1\\tcodex\\tagent\\t/tmp/project\\n",
            "other\\t0\\t@3\\t1\\t2\\tbash\\tterminal\\t/tmp/other\\n",
            "project\\t1\\t@1\\t1\\t1\\tnvim\\teditor\\t/tmp/project\\n' ;;\n",
            "*) exit 1 ;;\nesac\n",
        )).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let sessions = SessionBackend::new(executable).list().unwrap();
    assert_eq!(
        sessions[0].windows.iter().map(|window| window.index).collect::<Vec<_>>(),
        vec![1, 3]
    );
    assert_eq!(sessions[0].windows[0].name, "editor");
    assert_eq!(sessions[1].windows[0].name, "terminal");
    assert_eq!(sessions[1].windows[0].index, 0);
    fs::remove_dir_all(temp).unwrap();
}

#[cfg(unix)]
fn prepare_host_session_with_listing(listing: &str, tmux: Option<&str>) -> String {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    const EXECUTABLE_ENV: &str = "CANOPY_TEST_PREPARE_HOST_EXECUTABLE";
    const LISTING_ENV: &str = "CANOPY_TEST_PREPARE_HOST_LISTING";
    const LOG_ENV: &str = "CANOPY_TEST_PREPARE_HOST_LOG";
    if let Some(executable) = std::env::var_os(EXECUTABLE_ENV) {
        let result = SessionBackend::new(executable).prepare_host_session();
        if std::env::var_os("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE").is_some() {
            assert!(matches!(result, Err(SessionError::OutsideTmux)));
        } else {
            result.unwrap();
        }
        std::process::exit(0);
    }
    let temp = std::env::temp_dir().join(format!(
        "canopy-prepare-host-test-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&temp).unwrap();
    let executable = temp.join("tmux");
    let log = temp.join("commands.log");
    fs::write(
            &executable,
            concat!(
                "#!/bin/sh\n",
                "printf '%s\\n' \"$*\" >> \"$CANOPY_TEST_PREPARE_HOST_LOG\"\n",
                "case \"$1\" in\n",
                "rename-window) [ \"$2\" = canopy ] || exit 1 ;;\n",
                "list-sessions) printf '%s' \"$CANOPY_TEST_PREPARE_HOST_LISTING\" ;;\n",
                "list-windows) : ;;\n",
                "rename-session) [ \"$2\" = -t ] && [ \"$3\" = '=0' ] && [ \"$4\" = main ] || exit 1 ;;\n",
                "*) exit 1 ;;\nesac\n",
            ),
        )
        .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(EXECUTABLE_ENV, &executable)
        .env(LISTING_ENV, listing)
        .env(LOG_ENV, &log)
        .env_remove("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE");
    match tmux {
        Some(value) => {
            command.env("TMUX", value);
        }
        None => {
            command.env_remove("TMUX").env("CANOPY_TEST_PREPARE_HOST_EXPECT_OUTSIDE", "1");
        }
    }
    let output = command.output().unwrap();
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    fs::remove_dir_all(temp).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    recorded
}

#[cfg(unix)]
#[test]
fn prepare_host_session_renames_window_and_default_session() {
    let recorded = prepare_host_session_with_listing("0\n", Some("/tmp/tmux,1,0"));
    assert!(recorded.lines().any(|line| line == "rename-window canopy"));
    assert!(recorded.lines().any(|line| line == "rename-session -t =0 main"));
}

#[cfg(unix)]
#[test]
fn prepare_host_session_skips_session_rename_when_not_only_default() {
    let named = prepare_host_session_with_listing("main\n", Some("/tmp/tmux,1,0"));
    assert!(named.lines().any(|line| line == "rename-window canopy"));
    assert!(!named.contains("rename-session"));
    let extra = prepare_host_session_with_listing("0\nproject\n", Some("/tmp/tmux,1,0"));
    assert!(extra.lines().any(|line| line == "rename-window canopy"));
    assert!(!extra.contains("rename-session"));
}

#[cfg(unix)]
#[test]
fn prepare_host_session_requires_tmux() {
    let recorded = prepare_host_session_with_listing("0\n", None);
    assert!(recorded.is_empty());
}

#[cfg(unix)]
struct TestServer {
    directory: PathBuf,
    backend: SessionBackend,
}
#[cfg(unix)]
impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.backend.command(["kill-server"]);
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[cfg(unix)]
fn test_server() -> (TestServer, PathBuf) {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let directory = std::env::temp_dir().join(format!(
        "canopy-restore-{}",
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    let project = directory.join("project");
    fs::create_dir_all(&project).unwrap();
    let session_name = Session::name_for_path(&project);
    fs::write(directory.join("lazygit"), "#!/bin/sh\nexec sleep 120\n").unwrap();
    fs::set_permissions(directory.join("lazygit"), fs::Permissions::from_mode(0o755)).unwrap();
    let executable = directory.join("tmux-wrapper");
    fs::write(
        &executable,
        format!(
            r#"#!/bin/sh
root=$(dirname "$0")
PATH="$root:$PATH"
export PATH
unset TMUX
if [ "$1" = new-window ] && [ -f "$root/fail-agent" ]; then
    previous=
    for argument do
        if [ "$previous" = -n ] && [ "$argument" = agent ]; then
            echo 'agent launch failed' >&2
            exit 1
        fi
        previous=$argument
    done
fi
if [ "$1" = swap-window ] && [ -f "$root/close-session" ]; then
    tmux -S "$root/socket" kill-session -t '={session_name}'
fi
exec tmux -S "$root/socket" -f /dev/null "$@"
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let server = TestServer { directory, backend: SessionBackend::new(executable) };
    (server, project)
}

#[cfg(unix)]
#[test]
fn stop_only_targets_the_original_owned_session() {
    if Command::new("tmux").arg("-V").output().is_err() {
        return;
    }
    let (server, a) = test_server();
    let b = server.directory.join("other/project");
    std::fs::create_dir_all(&b).unwrap();
    let backend = &server.backend;
    let create = |path: &Path| backend.create(path, "exec sleep 120", "exec sleep 120").unwrap();
    let first = create(&a);
    let second = create(&b);
    let projects = backend.list().unwrap();
    assert_eq!(projects.len(), 2);
    let original = projects.iter().find(|s| s.name == first.name).unwrap();
    let other = projects.iter().find(|s| s.name == second.name).unwrap();
    let panes =
        || backend.command(["list-panes", "-s", "-t", &original.id, "-F", "#{pane_pid}"]).unwrap();
    let before = panes();
    backend.stop(&other.name, &other.id).unwrap();
    create(&b);
    assert!(backend.stop(&other.name, &other.id).is_err());
    assert_eq!(backend.list().unwrap().len(), 2);
    assert_eq!(before, panes());

    // An unrelated session with even the exact generated name is off limits.
    backend.command(["kill-session", "-t", &other.name]).unwrap();
    let foreign = backend
        .command([
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{session_id}",
            "-s",
            &other.name,
            "exec sleep 120",
        ])
        .unwrap();
    assert_eq!(backend.list().unwrap().len(), 1);
    assert!(backend.stop(&other.name, foreign.trim()).is_err());
    assert!(backend.start_or_restore(&b, "true", "true").is_err());
    backend.command(["has-session", "-t", foreign.trim()]).unwrap();
    assert_eq!(before, panes());
}

#[cfg(unix)]
#[test]
fn start_or_restore_repairs_a_live_layout_and_can_retry_after_failure() {
    use std::fs;
    if Command::new("tmux").arg("-V").output().is_err() {
        return;
    }
    let (server, project) = test_server();
    let session_name = Session::name_for_path(&project);
    let backend = &server.backend;
    assert!(backend.list().unwrap().is_empty());
    let prepare =
        || backend.start_or_restore(&project, "exec sleep 120", "exec sleep 120").unwrap();
    let PreparedSession::Created(created) = prepare() else { panic!("expected a new session") };
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let command = |args: &[&str]| {
        backend.command(args.iter().copied()).unwrap_or_else(|error| panic!("{args:?}: {error}"))
    };
    let session = format!("={session_name}:");
    let target = |index| format!("={session_name}:{index}");
    let windows = || backend.session_windows(&session).unwrap();
    let first = windows();
    assert_eq!(
        first.iter().map(|window| window.name.as_str()).collect::<Vec<_>>(),
        ["editor", "agent", "terminal", "git"]
    );
    let editor = &first[0].id;
    let git = &first[3].id;
    command(&["kill-window", "-t", &target(1)]);
    command(&["rename-window", "-t", &target(2), "notes"]);
    let notes = &first[2].id;
    command(&["set-option", "-t", "$0", "base-index", "1"]);
    command(&["new-window", "-d", "-t", &target(7), "-n", "editor"]);
    command(&["new-window", "-d", "-t", &target(10), "-n", "logs"]);
    command(&["split-window", "-t", &target(2), "exec sleep 120"]);
    command(&["select-window", "-t", &target(2)]);
    let pane = || command(&["display-message", "-p", "-t", &session, "#{pane_id}"]);
    let active_pane = pane();
    let pane_ids = || command(&["list-panes", "-s", "-t", &session, "-F", "#{pane_id}"]);
    let original_panes = pane_ids();
    let before = windows();
    command(&["set-option", "-t", "$0", "renumber-windows", "on"]);

    fs::write(server.directory.join("fail-agent"), "").unwrap();
    let PreparedSession::Restored(partial) = prepare() else { panic!("expected restore") };
    assert_eq!(partial.errors, ["failed to open window agent: agent launch failed"]);
    assert!(windows().iter().any(|window| window.index == 3 && window.name == "terminal"));

    fs::remove_file(server.directory.join("fail-agent")).unwrap();
    let PreparedSession::Restored(restored) = prepare() else { panic!("expected restore") };
    assert!(restored.errors.is_empty(), "{:?}", restored.errors);
    assert!(restored.changed);
    let after = windows();
    assert_eq!(
        after.iter().map(|window| (window.index, window.name.as_str())).collect::<Vec<_>>(),
        [
            (1, "editor"),
            (2, "agent"),
            (3, "terminal"),
            (4, "git"),
            (5, "notes"),
            (7, "editor"),
            (10, "logs")
        ]
    );
    assert_eq!(&after[0].id, editor);
    assert_eq!(&after[3].id, git);
    assert_eq!(&after[4].id, notes);
    for window in before {
        let preserved = after.iter().find(|other| other.id == window.id).unwrap();
        assert_eq!(preserved.pane_count, window.pane_count);
    }
    assert_eq!(pane(), active_pane);
    let restored_panes = pane_ids();
    for pane in original_panes.lines() {
        assert!(restored_panes.lines().any(|current| current == pane));
    }

    let PreparedSession::Restored(unchanged) = prepare() else { panic!("expected restore") };
    assert!(unchanged.errors.is_empty());
    assert!(!unchanged.changed);
    assert_eq!(windows(), after);

    command(&["swap-window", "-d", "-s", &target(1), "-t", &target(4)]);
    fs::write(server.directory.join("close-session"), "").unwrap();
    let PreparedSession::Restored(interrupted) = prepare() else { panic!("expected restore") };
    assert!(interrupted.errors.iter().any(|error| error.contains("could not reorder windows")));
    assert!(backend.list().unwrap().is_empty());
    fs::remove_file(server.directory.join("close-session")).unwrap();
    let PreparedSession::Created(restarted) = prepare() else { panic!("expected a new session") };
    assert!(restarted.errors.is_empty(), "{:?}", restarted.errors);
}

#[cfg(unix)]
fn create_with_fake_tmux(agent: &str) -> (String, CreatedSession, String) {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    // Tests run in parallel, so a timestamp alone can name the same directory twice.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let temp = std::env::temp_dir().join(format!(
        "canopy-create-test-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(temp.join(".git")).unwrap();
    let executable = temp.join("tmux");
    let log = temp.join("commands.log");
    let agent_body = match agent {
        "timeout" => "if [ \"$window\" = agent ]; then sleep 5; fi\n",
        "error" => "if [ \"$window\" = agent ]; then echo agent failed >&2; exit 1; fi\n",
        _ => "",
    };
    fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nwindow=\nprev=\nfor arg in \"$@\"; do\n  if [ \"$prev\" = -n ]; then window=\"$arg\"; fi\n  prev=\"$arg\"\ndone\n{agent_body}case \"$1\" in new-session) echo '$1' ;; set-option|new-window|select-window) ;; *) exit 1 ;; esac\n",
                log = log.display(),
                agent_body = agent_body,
            ),
        )
        .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    let created = SessionBackend::new(&executable)
        // The first exec of a freshly written script can take several hundred
        // milliseconds on macOS while the system scans it.
        .with_command_timeout(Duration::from_millis(1500))
        .create(&temp, "nvim", "codex")
        .unwrap();
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    let project = temp.file_name().unwrap().to_string_lossy().into_owned();
    fs::remove_dir_all(&temp).unwrap();
    (project, created, recorded)
}

#[cfg(unix)]
#[test]
fn create_opens_remaining_windows_when_one_fails() {
    let (project, created, recorded) = create_with_fake_tmux("error");
    assert!(recorded.lines().any(|line| line.contains("-n terminal")));
    assert!(recorded.lines().any(|line| line.contains("-n git")));
    assert!(recorded.lines().any(|line| line.starts_with("select-window ")));
    assert_eq!(
        created.errors,
        vec![format!("{project} failed to open window agent: agent failed")]
    );
}

#[cfg(unix)]
#[test]
fn create_reports_a_timed_out_window_and_opens_the_rest() {
    let (project, created, recorded) = create_with_fake_tmux("timeout");
    assert!(recorded.lines().any(|line| line.contains("-n terminal")));
    assert!(recorded.lines().any(|line| line.contains("-n git")));
    assert_eq!(created.errors, vec![format!("{project} failed to open window agent: timed out")]);
}
