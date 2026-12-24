//! Verifies layout, selection provenance, and pathname limits.

use super::*;

fn environment(key: &str) -> Option<OsString> {
    Some(
        match key {
            ENV_HARN_HOME => "state",
            ENV_HARN_SOCKET => "custom.sock",
            "HOME" => "/users/alice",
            _ => return None,
        }
        .into(),
    )
}

#[test]
fn layout_is_rooted_in_one_home() {
    let h = HarnHome::try_new("/h").unwrap();
    for (path, relative) in [
        (h.db_path(), "state.db"),
        (h.run_dir(), "run"),
        (h.socket_path(), "run/harnd.sock"),
        (h.logs_dir(), "logs"),
        (h.log_file_path(), "logs/harnd.log"),
        (h.accounts_dir(), "accounts"),
        (h.worktrees_dir(), "worktrees"),
        (h.data_dir_lock_path(), "harnd.lock"),
    ] {
        assert_eq!(path, Path::new("/h").join(relative));
    }
    assert!(matches!(
        HarnHome::try_new(""),
        Err(PathResolutionError::EmptyDataDirOverride)
    ));
}

#[test]
fn client_prefers_explicit_endpoints_even_at_default_path() {
    let cwd = Path::new("/cwd");
    let default = Path::new("/users/alice/.harn/run/harnd.sock");
    for target in [
        resolve_client_target_with_env(Some(default), cwd, environment).unwrap(),
        resolve_client_target_with_env(None, cwd, |k| {
            (k == ENV_HARN_SOCKET).then(|| default.into())
        })
        .unwrap(),
    ] {
        assert_eq!(target.socket_path(), default);
        assert!(target.home().is_none());
    }
    let env = resolve_client_target_with_env(None, cwd, environment).unwrap();
    assert_eq!(env, DaemonTarget::ExplicitSocket("/cwd/custom.sock".into()));
    let cli =
        resolve_client_target_with_env(Some(Path::new("cli.sock")), cwd, environment).unwrap();
    assert_eq!(cli.socket_path(), Path::new("/cwd/cli.sock"));
}

#[test]
fn empty_environment_falls_through_to_home() {
    let cwd = Path::new("/cwd");
    for (empty_key, expected) in [
        (ENV_HARN_SOCKET, "/cwd/state"),
        (ENV_HARN_HOME, "/users/alice/.harn"),
    ] {
        let lookup = |key: &str| {
            if key == ENV_HARN_SOCKET || key == empty_key {
                Some(OsString::new())
            } else {
                environment(key)
            }
        };
        let client = resolve_client_target_with_env(None, cwd, lookup).unwrap();
        let daemon = resolve_daemon_paths_with_env(None, None, cwd, lookup).unwrap();
        assert_eq!(client.home(), Some(daemon.home()));
        assert_eq!(daemon.home().data_dir(), Path::new(expected));
        assert_eq!(
            client.socket_path(),
            Path::new(expected).join("run/harnd.sock")
        );
        assert_eq!(daemon.socket_path(), client.socket_path());
    }
}

#[test]
fn daemon_selects_overrides_independently() {
    let cwd = Path::new("/cwd");
    let paths =
        resolve_daemon_paths_with_env(Some(Path::new("data")), None, cwd, environment).unwrap();
    assert_eq!(paths.home().data_dir(), Path::new("/cwd/data"));
    assert_eq!(paths.socket_path(), Path::new("/cwd/custom.sock"));
    let paths =
        resolve_daemon_paths_with_env(None, Some(Path::new("cli.sock")), cwd, environment).unwrap();
    assert_eq!(paths.home().data_dir(), Path::new("/cwd/state"));
    assert_eq!(paths.socket_path(), Path::new("/cwd/cli.sock"));
}

#[test]
fn empty_overrides_and_missing_home_are_errors() {
    let cwd = Path::new("/cwd");
    let empty = Some(Path::new(""));
    assert!(matches!(
        resolve_client_target_with_env(empty, cwd, environment),
        Err(PathResolutionError::EmptySocketOverride)
    ));
    assert!(matches!(
        resolve_daemon_paths_with_env(empty, None, cwd, environment),
        Err(PathResolutionError::EmptyDataDirOverride)
    ));
    assert!(matches!(
        resolve_daemon_paths_with_env(None, empty, cwd, environment),
        Err(PathResolutionError::EmptySocketOverride)
    ));
    assert!(matches!(
        resolve_client_target_with_env(None, cwd, |_| Some(OsString::new())),
        Err(PathResolutionError::MissingHomeDir)
    ));
    assert!(matches!(
        resolve_daemon_paths_with_env(None, Some(cwd), cwd, |_| None),
        Err(PathResolutionError::MissingHomeDir)
    ));
}

#[test]
fn length_counts_bytes_after_resolution_and_only_for_selected_socket() {
    let cwd = Path::new("/cwd");
    let exact = "x".repeat(MAX_SOCKET_PATH_BYTES);
    validate_socket_path_len(Path::new(&exact)).unwrap();
    let long = "é".repeat(MAX_SOCKET_PATH_BYTES.div_ceil(2));
    assert!(matches!(
        validate_socket_path_len(Path::new(&long)),
        Err(PathResolutionError::SocketPathTooLong { byte_len, max_bytes, .. })
            if byte_len == long.len() && max_bytes == MAX_SOCKET_PATH_BYTES
    ));
    assert!(resolve_client_target_with_env(Some(Path::new(&exact)), cwd, environment).is_err());
    let home = Some(Path::new(&exact));
    assert!(resolve_daemon_paths_with_env(home, None, cwd, |_| None).is_err());
    assert!(resolve_daemon_paths_with_env(home, Some(Path::new("/s")), cwd, |_| None).is_ok());
}

#[test]
fn executable_precedence_and_broken_packages() {
    use std::fs;
    use std::os::unix::fs::symlink;
    let root = env::current_dir()
        .unwrap()
        .join(format!(".harnd-test-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let installed = bin.join("harnd");
    let sibling = root.join("harnd");
    let client = env::current_exe().unwrap();
    symlink(&client, &installed).unwrap();
    let resolve = |override_path: Option<&Path>, path: &Path| {
        resolve_daemon_executable_with_env(
            || Ok(root.join("harn")),
            |k| match k {
                ENV_HARN_DAEMON_BIN => override_path.map(|p| p.as_os_str().to_owned()),
                "PATH" => Some(path.as_os_str().to_owned()),
                _ => None,
            },
        )
    };
    let relative = bin.strip_prefix(env::current_dir().unwrap()).unwrap();
    assert!(matches!(
        resolve(None, relative),
        Err(DaemonBinaryError::NotFound)
    ));
    let paths = env::join_paths([Path::new(""), relative, &root, &bin]).unwrap();
    assert_eq!(resolve(None, Path::new(&paths)).unwrap(), installed);
    symlink(root.join("missing"), &sibling).unwrap();
    assert!(matches!(
        resolve(None, &bin),
        Err(DaemonBinaryError::InvalidSibling(_))
    ));
    fs::remove_file(&sibling).unwrap();
    fs::create_dir(&sibling).unwrap();
    assert!(matches!(
        resolve(None, &bin),
        Err(DaemonBinaryError::InvalidSibling(_))
    ));
    fs::remove_dir(&sibling).unwrap();
    fs::write(&sibling, "").unwrap();
    assert!(matches!(
        resolve(None, &bin),
        Err(DaemonBinaryError::InvalidSibling(_))
    ));
    assert_eq!(resolve(Some(&client), &bin).unwrap(), client);
    fs::remove_file(&sibling).unwrap();
    symlink(&client, &sibling).unwrap();
    assert_eq!(resolve(None, &bin).unwrap(), sibling);
    let plain = root.join("plain");
    fs::write(&plain, "").unwrap();
    for invalid in [
        Path::new(""),
        Path::new(" "),
        &root.join("missing"),
        &plain,
        &bin,
    ] {
        assert!(matches!(
            resolve(Some(invalid), &bin),
            Err(DaemonBinaryError::InvalidOverride(_))
        ));
    }
    fs::remove_dir_all(root).unwrap();
}
