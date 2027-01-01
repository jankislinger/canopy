use crate::{
    app::AppState,
    backend::{
        git::{GitCommit, GitStatus, WorkingTree},
        sessions::SessionBackend,
    },
    config::Settings,
};
use std::path::PathBuf;

pub(super) fn test_state() -> AppState {
    let mut state = AppState::with_repositories(
        PathBuf::from("/home/test"),
        Vec::new(),
        SessionBackend::default(),
        Settings::default(),
        None,
    );
    state.tree.selected = state.tree.home.join("repo");
    state.git.status = Some(GitStatus {
        repository: PathBuf::from("/home/test/repo"),
        branch: "main".into(),
        working_tree: WorkingTree::Clean,
        commits: vec![
            GitCommit {
                sha: "123456".into(),
                author: "AL".into(),
                authored_by_user: true,
                message: "latest".into(),
                age: "1 hour ago".into(),
            },
            GitCommit {
                sha: "abcdef".into(),
                author: "GH".into(),
                authored_by_user: false,
                message: "older".into(),
                age: "2 hours ago".into(),
            },
        ],
    });
    state
}
