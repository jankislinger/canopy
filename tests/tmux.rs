//! End-to-end test of the built binary. Run with `cargo test --test tmux -- --ignored`.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::json;
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap_or_else(|e| panic!("{command:?}: {e}"));
    assert!(output.status.success(), "{command:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
}

struct Fixture {
    home: PathBuf,
    root: PathBuf,
    socket: PathBuf,
    target: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.server().arg("kill-server").output();
        let _ = fs::remove_dir_all(&self.home);
        let _ = fs::remove_dir_all(&self.target);
    }
}

impl Fixture {
    fn new() -> Self {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        // Keep Unix socket paths short even on systems with a long TMPDIR.
        let home = Path::new("/tmp").join(format!("canopy-{nonce:x}"));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let home = home.canonicalize().unwrap();
        // The temporary filesystem may be mounted noexec. Compile the fixture
        // alongside this test binary so Cargo can execute its unit tests.
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("rustonly-{nonce:x}"));
        let fixture = Self { root: home.join("projects"), socket: home.join("sock"), home, target };
        fs::create_dir(&fixture.root).unwrap();
        fixture
    }

    fn repo(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        run(Command::new("git").args(["init", "-q", "-b", "main"]).arg(&path));
        path
    }

    fn projects(&self) {
        let plain = self.repo("alpha");
        fs::write(
            plain.join("justfile"),
            r#"test:
    @echo TEST-PASSED

lint:
    @echo LINT-PASSED

greet who:
    @echo "Welcome {{who}}"

slow:
    @echo WAITING-FOR-CANCEL
    @sleep 60
"#,
        )
        .unwrap();
        let git = |args: &[&str]| {
            run(Command::new("git")
                .current_dir(&plain)
                .args([
                    "-c",
                    "user.name=Tester",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args))
        };
        git(&["add", "justfile"]);
        git(&["commit", "-qm", "Initial fixture"]);
        let mono = self.repo("mono");
        let mixed = self.repo("mixed");
        for path in [self.repo("rustonly"), mono.join("services/api"), mixed.clone()] {
            run(Command::new("cargo")
                .args(["init", "--lib", "--vcs", "none", "--offline"])
                .arg(path));
        }
        for path in [self.repo("pyonly"), mono.join("tools/api"), mixed] {
            run(Command::new("uv")
                .args([
                    "init",
                    "--lib",
                    "--offline",
                    "--no-workspace",
                    "--no-python-downloads",
                    "--no-pin-python",
                    "--python",
                    "3.11",
                    "--vcs",
                    "none",
                ])
                .arg(path));
        }
        self.repo("concealed");
        self.repo("excluded");
        self.repo(".invisible");
    }

    fn server(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .arg("-S")
            .arg(&self.socket)
            .args(["-f", "/dev/null"]);
        cmd
    }

    fn tmux(&self, args: &[&str]) -> String {
        run(self.server().args(args))
    }

    fn launch(&self) -> Box<dyn portable_pty::Child + Send + Sync> {
        let config = self.home.join("settings.json");
        let settings = json!({
            "extra_skipped_dirs":["excluded"],
            "commands":{"editor":"echo GLOBAL-EDITOR; exec cat","agent":"echo GLOBAL-AGENT; exec cat"},
            "directory_overrides":{
                "~/projects/concealed":{"display":"hidden"},
                "~/projects/mono":{"display":"collapsed","commands":{"agent":"echo MONO-AGENT; exec cat"}},
                "~/projects/mono/services/api":{"commands":{"editor":"echo API-EDITOR; exec cat"}}
            }
        });
        fs::write(&config, settings.to_string()).unwrap();
        // Keep interactive programs and update requests local to this test.
        // A symlink named lazygit can change how a multicall cat binary dispatches.
        let bin = self.target.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let script = |name: &str, body: &str| {
            let path = bin.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        script("lazygit", "exec cat");
        script("curl", "exit 1");
        // Exercise the same keys and argument handling without requiring Just in CI.
        if Command::new("just").arg("--version").output().is_err() {
            script(
                "just",
                r#"
[ -f justfile ] || exit 1
case "$1" in
    --list) printf 'greet who\nlint\nslow\ntest\n' ;;
    test) echo TEST-PASSED ;;
    lint) echo LINT-PASSED ;;
    --justfile)
        [ "$2" = "$PWD/justfile" ] || exit 1
        case "$3" in
            greet) [ "$#" = 4 ] && echo "Welcome $4" ;;
            slow) echo WAITING-FOR-CANCEL; exec sleep 60 ;;
            *) exit 1 ;;
        esac ;;
    *) exit 1 ;;
esac
"#,
            );
        }
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        let rustup = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".rustup"));
        run(self
            .server()
            .env("RUSTUP_HOME", rustup)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_HOME", self.home.join(".cargo"))
            .env("CARGO_TERM_COLOR", "never")
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("HOME", &self.home)
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            .env_remove("REX_BLOCK")
            .current_dir(&self.home)
            .args([
                "new-session",
                "-d",
                "-x",
                "180",
                "-y",
                "42",
                "-s",
                "host",
                "-n",
                "canopy",
                env!("CARGO_BIN_EXE_canopy"),
                "--config-file",
            ])
            .arg(config)
            .arg(&self.root));

        // A real attached client is required for switch-client and the active-session picker.
        let pair = native_pty_system()
            .openpty(PtySize { rows: 42, cols: 180, ..Default::default() })
            .unwrap();
        let mut attach = CommandBuilder::new("tmux");
        attach.env_remove("TMUX");
        attach.env("TERM", "xterm-256color");
        attach.arg("-S");
        attach.arg(&self.socket);
        attach.args(["attach-session", "-E", "-t", "host"]);
        let client = pair.slave.spawn_command(attach).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        thread::spawn(move || {
            let _ = io::copy(&mut reader, &mut io::sink());
        });
        client
    }

    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-t", "host:canopy"])
    }

    fn keys(&self, keys: &[&str]) {
        self.tmux(&[&["send-keys", "-t", "host:canopy"][..], keys].concat());
    }

    #[track_caller]
    fn wait(&self, description: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "Timed out waiting for {description}\n{}",
                self.screen()
            );
            thread::sleep(Duration::from_millis(40));
        }
    }

    #[track_caller]
    fn expect(&self, text: &str) {
        self.wait(text, || self.screen().contains(text));
    }

    #[track_caller]
    fn dismiss(&self, title: &str) {
        self.keys(&["Escape"]);
        self.wait("popup to close", || !self.screen().contains(title));
    }

    fn select(&self, path: &str) {
        self.keys(&["/", path, "Enter"]);
        self.expect(self.root.join(path).to_str().unwrap());
    }

    fn active(&self, target: &str) {
        self.wait(target, || {
            self.tmux(&["list-clients", "-F", "#{session_name}:#{window_name}"]) == target
        });
    }

    fn back(&self) {
        self.tmux(&["switch-client", "-t", "host:canopy"]);
        self.active("host:canopy");
    }

    fn session(&self, path: &str) -> String {
        canopy::backend::sessions::Session::name_for_path(&self.root.join(path))
    }

    fn windows(&self, session: &str) -> String {
        self.tmux(&["list-windows", "-t", session, "-F", "#{window_name}"])
    }
}

fn discovery(app: &Fixture) {
    app.expect("Initial fixture");
    app.active("host:canopy");
    app.expect("branch: main");
    app.expect("clean");
    let screen = app.screen();
    for (name, kinds) in [
        ("alpha", "[Git]"),
        ("rustonly", "[Git,Rust]"),
        ("pyonly", "[Git,Python]"),
        ("mixed", "[Git,Python,Rust]"),
    ] {
        assert!(screen.lines().any(|line| line.contains(name) && line.contains(kinds)), "{screen}");
    }
    assert!(!screen.contains("concealed") && !screen.contains("services"));
    app.keys(&["H"]);
    app.expect("concealed");
    assert!(!app.screen().contains("excluded") && !app.screen().contains("invisible"));
    app.keys(&["H", "/", "mono", "Enter", "Right"]);
    app.expect("services");
    app.expect("tools");
    app.keys(&["Left"]);
    app.wait("collapsed monorepo", || !app.screen().contains("services"));
    app.keys(&["/", "zzz"]);
    app.expect("Find project 0/");
    app.dismiss("Find project");
    fs::write(app.root.join("alpha/new-file"), "untracked").unwrap();
    app.repo("added");
    app.keys(&["r"]);
    app.expect("added");
    app.select("alpha");
    app.expect("changes in project");
    app.expect("Just recipes:");
}

fn recipes(app: &Fixture) {
    for (key, marker) in [("t", "TEST-PASSED"), ("l", "LINT-PASSED")] {
        app.keys(&[key]);
        app.expect(marker);
        app.dismiss(marker);
    }
    app.keys(&[":", "zzz", "Enter"]);
    app.expect("No matching recipe selected");
    app.keys(&["C-u", "greet", "Tab", "'two words'", "Enter"]);
    app.expect("Welcome two words");
    app.dismiss("Welcome two words");
    app.keys(&[":", "slow", "Enter"]);
    app.expect("WAITING-FOR-CANCEL");
    app.dismiss("WAITING-FOR-CANCEL");
    app.select("rustonly");
    app.keys(&[":"]);
    app.expect("No justfile");
    app.keys(&["t"]);
    app.expect("$ cargo test");
    app.expect("test result: ok");
    app.dismiss("test result: ok");
}

fn sessions(app: &Fixture) {
    app.select("mono/services/api");
    let first = app.session("mono/services/api");
    app.keys(&["s"]);
    app.expect("3: git");
    app.active("host:canopy");
    assert_eq!(app.windows(&first), "editor\nagent\nterminal\ngit");
    for (window, marker) in [("editor", "API-EDITOR"), ("agent", "MONO-AGENT")] {
        let target = format!("{first}:{window}");
        app.wait(marker, || app.tmux(&["capture-pane", "-p", "-t", &target]).contains(marker));
    }
    app.keys(&["o", "9"]);
    app.expect("No window 9");
    app.keys(&["o", "1"]);
    app.active(&format!("{first}:agent"));
    app.back();
    app.tmux(&["kill-window", "-t", &format!("{first}:terminal")]);
    app.keys(&["s"]);
    app.wait("restored terminal", || app.windows(&first) == "editor\nagent\nterminal\ngit");
    app.expect("Restored windows for");
    app.expect("2: terminal");
    app.keys(&["Enter"]);
    app.active(&format!("{first}:agent"));
    app.back();

    app.select("mono/tools/api");
    let second = app.session("mono/tools/api");
    app.keys(&["Enter"]);
    app.active(&format!("{second}:editor"));
    app.back();
    app.keys(&["a"]);
    app.expect("Active sessions (2)");
    app.keys(&["Up", "Enter"]);
    app.active(&format!("{first}:agent"));
    app.back();
    app.keys(&["x"]);
    app.expect("Confirm stop");
    app.keys(&["n"]);
    app.wait("cancelled stop", || !app.screen().contains("Confirm stop"));
    assert!(app.windows(&first).contains("agent"));
    app.keys(&["x", "y"]);
    app.wait("only the confirmed project stopped", || {
        let names = app.tmux(&["list-sessions", "-F", "#{session_name}"]);
        !names.contains(&first) && names.contains(&second)
    });
    app.expect("Stopped canopy-");
    app.keys(&["c"]);
    app.active("host:api");
    assert_eq!(
        Path::new(&app.tmux(&["display-message", "-p", "-t", "host:api", "#{pane_current_path}"])),
        app.root.join("mono/services/api")
    );
    app.back();
    app.keys(&["q"]);
    app.wait("Canopy exit", || !app.windows("host").contains("canopy"));
    assert!(app.windows(&second).contains("editor"));
}

#[test]
#[ignore = "requires tmux, git, cargo and uv"]
fn project_workflows() {
    let app = Fixture::new();
    app.projects();
    let mut client = app.launch();
    discovery(&app);
    recipes(&app);
    sessions(&app);
    drop(app);
    client.wait().unwrap();
}
