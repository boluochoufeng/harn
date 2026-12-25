//! Resolves workspace-local editor targets and launches a detached editor with literal arguments.

use crate::env::{LaunchEnvCache, LaunchEnvMode, LaunchEnvironment};
use crate::prefs::{EditorPreset, ExternalEditorPreference};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::{fs::PermissionsExt as _, process::CommandExt as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::{env, fs, io};

/// Identifies a catalog workspace or a current file on the new side of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenTarget {
    /// Opens the checkout directory itself.
    Workspace {
        /// Identifies the checkout on the local host.
        root: PathBuf,
    },
    /// Resolves a repository-relative path under its owning checkout.
    File {
        /// Bounds the resolved path after following links.
        workspace_root: PathBuf,
        /// Carries the current file name from the diff document.
        rel_path: String,
        /// Requests a one-based line when supported.
        line: Option<u32>,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct ResolvedTarget {
    path: PathBuf,
    line: Option<u32>,
}

/// Describes a failure before the editor starts.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EditorError {
    /// Reports a non-local workspace path.
    #[error("Workspace path must be absolute: {0}")]
    RelativeRoot(PathBuf),
    /// Preserves the operating system error resolving a checkout.
    #[error("Cannot access workspace {0}: {1}")]
    WorkspaceUnavailable(PathBuf, #[source] io::Error),
    /// Rejects a checkout replaced by a file.
    #[error("Workspace is not a directory: {0}")]
    NotDirectory(PathBuf),
    /// Rejects traversal and malformed repository paths.
    #[error("Invalid workspace-relative file path")]
    InvalidPath,
    /// Reports missing files and broken links.
    #[error("Cannot access file {0}: {1}")]
    FileNotFound(PathBuf, #[source] io::Error),
    /// Rejects links leaving the checkout.
    #[error("File is outside the workspace: {0}")]
    OutsideWorkspace(PathBuf),
    /// Rejects directory and device targets.
    #[error("Not a regular file: {0}")]
    NotFile(PathBuf),
    /// Reports an empty or malformed command.
    #[error("Enter an editor command with balanced quotes.")]
    InvalidCustomCommand,
    /// Reports a missing or non-executable program.
    #[error("Editor executable not found: {0}")]
    ExecutableNotFound(String),
    /// Preserves operating system errors starting the launch thread or editor.
    #[error("Cannot start editor: {0}")]
    Launch(#[from] io::Error),
}

fn resolve_target(target: &OpenTarget) -> Result<ResolvedTarget, EditorError> {
    let root = match target {
        OpenTarget::Workspace { root } => root,
        OpenTarget::File {
            workspace_root,
            rel_path,
            ..
        } => {
            let path = Path::new(rel_path);
            if rel_path.is_empty()
                || rel_path.contains('\0')
                || path.is_absolute()
                || path.components().any(|c| {
                    matches!(
                        c,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                return Err(EditorError::InvalidPath);
            }
            workspace_root
        }
    };
    if !root.is_absolute() {
        return Err(EditorError::RelativeRoot(root.clone()));
    }
    let root =
        fs::canonicalize(root).map_err(|e| EditorError::WorkspaceUnavailable(root.clone(), e))?;
    if !root.is_dir() {
        return Err(EditorError::NotDirectory(root));
    }
    let OpenTarget::File { rel_path, line, .. } = target else {
        return Ok(ResolvedTarget {
            path: root,
            line: None,
        });
    };
    let candidate = root.join(rel_path);
    let path = fs::canonicalize(&candidate).map_err(|e| EditorError::FileNotFound(candidate, e))?;
    if !path.starts_with(&root) {
        return Err(EditorError::OutsideWorkspace(path));
    }
    if !path.is_file() {
        return Err(EditorError::NotFile(path));
    }
    Ok(ResolvedTarget {
        path,
        line: line.filter(|n| *n > 0),
    })
}

#[derive(Debug)]
struct EditorCommand {
    program: PathBuf,
    args: Vec<OsString>,
    env: BTreeMap<String, String>,
}

fn executable(name: &str, search: &OsStr) -> Result<PathBuf, EditorError> {
    let program = Path::new(name);
    let runnable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let found = if program.is_absolute() {
        runnable(program).then(|| program.to_owned())
    } else if program.file_name() == Some(program.as_os_str()) {
        env::split_paths(search)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(program))
            .find(|p| runnable(p))
    } else {
        None
    };
    found.ok_or_else(|| EditorError::ExecutableNotFound(name.into()))
}

fn parse(command: &str) -> Result<(String, Vec<String>), EditorError> {
    let mut words = shell_words::split(command)
        .map_err(|_| EditorError::InvalidCustomCommand)?
        .into_iter();
    let name = words
        .next()
        .filter(|s| !s.trim().is_empty() && !command.contains('\0'))
        .ok_or(EditorError::InvalidCustomCommand)?;
    Ok((name, words.collect()))
}

/// Checks command syntax without requiring the editor to be installed.
pub(crate) fn validate_custom_command(command: &str) -> Result<(), String> {
    parse(command).map(|_| ()).map_err(|e| e.to_string())
}

enum LineSyntax {
    None,
    GotoColon,
    Colon,
}

impl LineSyntax {
    fn for_preset(preset: EditorPreset) -> Self {
        match preset {
            EditorPreset::VsCode | EditorPreset::Cursor => Self::GotoColon,
            EditorPreset::Zed => Self::Colon,
        }
    }

    fn infer(program: &Path) -> Self {
        match program.file_name().and_then(OsStr::to_str) {
            Some("code" | "code-insiders" | "cursor") => Self::GotoColon,
            Some("zed") => Self::Colon,
            Some("cli") if program.ends_with("Zed.app/Contents/MacOS/cli") => Self::Colon,
            _ => Self::None,
        }
    }
}

fn append_target(args: &mut Vec<OsString>, syntax: LineSyntax, target: &ResolvedTarget) {
    let mut location = target.path.clone().into_os_string();
    if let Some(line) = target.line
        && !matches!(syntax, LineSyntax::None)
    {
        if matches!(syntax, LineSyntax::GotoColon) {
            args.push("--goto".into());
        }
        location.push(format!(":{line}"));
    }
    args.push(location);
}

fn plan_launch(
    pref: &ExternalEditorPreference,
    target: &ResolvedTarget,
    launch_env: &LaunchEnvironment,
) -> Result<EditorCommand, EditorError> {
    let vars = &launch_env.vars;
    let search = vars
        .get("PATH")
        .map(OsString::from)
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    let resolve = |command: &str| {
        let (name, args) = parse(command)?;
        Ok::<_, EditorError>((executable(&name, &search)?, args))
    };
    let (program, base) = match pref {
        ExternalEditorPreference::Automatic => {
            let configured = ["VISUAL", "EDITOR"].into_iter().find_map(|key| {
                let value = vars.get(key).cloned().or_else(|| env::var(key).ok())?;
                resolve(&value).ok()
            });
            if let Some(configured) = configured {
                configured
            } else {
                #[cfg(target_os = "macos")]
                let opener = "/usr/bin/open";
                #[cfg(not(target_os = "macos"))]
                let opener = "xdg-open";
                (executable(opener, &search)?, vec![])
            }
        }
        ExternalEditorPreference::Custom { command } => resolve(command)?,
        ExternalEditorPreference::Preset { preset } => {
            let name = match preset {
                EditorPreset::VsCode => "code",
                EditorPreset::Cursor => "cursor",
                EditorPreset::Zed => "zed",
            };
            let program = executable(name, &search);
            #[cfg(target_os = "macos")]
            let program = program.or_else(|error| {
                let bundled = match preset {
                    EditorPreset::VsCode => {
                        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"
                    }
                    EditorPreset::Cursor => {
                        "/Applications/Cursor.app/Contents/Resources/app/bin/cursor"
                    }
                    EditorPreset::Zed => "/Applications/Zed.app/Contents/MacOS/cli",
                };
                executable(bundled, &search).map_err(|_| error)
            });
            (program?, vec![])
        }
    };
    let mut args = Vec::new();
    if matches!(pref, ExternalEditorPreference::Custom { .. })
        && base
            .iter()
            .any(|arg| arg.contains("{path}") || arg.contains("{line}"))
    {
        for arg in base {
            // Insert the path last so a literal placeholder in a filename stays literal.
            let arg = match target.line {
                Some(n) => arg.replace("{line}", &n.to_string()),
                None => arg.replace(":{line}", "").replace("{line}", ""),
            };
            args.push(arg.replace("{path}", &target.path.to_string_lossy()).into());
        }
    } else {
        args.extend(base.into_iter().map(OsString::from));
        let syntax = match pref {
            ExternalEditorPreference::Preset { preset } => LineSyntax::for_preset(*preset),
            ExternalEditorPreference::Automatic | ExternalEditorPreference::Custom { .. } => {
                LineSyntax::infer(&program)
            }
        };
        append_target(&mut args, syntax, target);
    }
    Ok(EditorCommand {
        program,
        args,
        env: vars.clone(),
    })
}

fn start(
    pref: &ExternalEditorPreference,
    target: &OpenTarget,
    cache: &LaunchEnvCache,
) -> Result<Child, EditorError> {
    let target = resolve_target(target)?;
    let env = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(cache.resolve(LaunchEnvMode::detect(), false));
    let cmd = plan_launch(pref, &target, &env)?;
    Ok(Command::new(&cmd.program)
        .args(&cmd.args)
        .envs(&cmd.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?)
}

/// Reports startup independently of the editor's lifetime.
///
/// # Cancel safety
///
/// Dropping the receiver leaves the detached thread responsible for reaping the child.
pub(crate) async fn launch(
    pref: ExternalEditorPreference,
    target: OpenTarget,
    cache: LaunchEnvCache,
) -> Result<(), EditorError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Allocate the reaper before spawning so thread creation failure cannot orphan a child.
    std::thread::Builder::new()
        .name("harn-editor-reap".into())
        .spawn(move || match start(&pref, &target, &cache) {
            Ok(mut child) => {
                let _ = tx.send(Ok(()));
                let _ = child.wait();
            }
            Err(error) => {
                let _ = tx.send(Err(error));
            }
        })?;
    rx.await.map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    //! Exercises local containment, command planning and the real process boundary.
    use super::*;
    use crate::env::LaunchEnvSource;
    use std::os::unix::fs::symlink;

    fn directory() -> PathBuf {
        let dir = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn file(root: &Path, name: &str) -> OpenTarget {
        OpenTarget::File {
            workspace_root: root.into(),
            rel_path: name.into(),
            line: Some(0),
        }
    }

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn custom(command: &str) -> ExternalEditorPreference {
        ExternalEditorPreference::Custom {
            command: command.into(),
        }
    }

    #[test]
    fn resolves_only_local_regular_files_inside_the_canonical_root() {
        let dir = directory();
        let root = dir.join("repo");
        let sibling = dir.join("repo-evil");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&sibling).unwrap();
        let checkout = dir.join("link");
        symlink(&root, &checkout).unwrap();
        let workspace = |root| resolve_target(&OpenTarget::Workspace { root });
        assert_eq!(workspace(checkout.clone()).unwrap().path, root);
        assert!(matches!(
            workspace("relative".into()),
            Err(EditorError::RelativeRoot(_))
        ));
        assert!(matches!(
            workspace(dir.join("gone")),
            Err(EditorError::WorkspaceUnavailable(..))
        ));
        for name in ["中文 文件.rs", "a;b$(id)", "-flag.rs"] {
            fs::write(root.join(name), "").unwrap();
            assert_eq!(
                resolve_target(&file(&checkout, name)).unwrap(),
                ResolvedTarget {
                    path: root.join(name),
                    line: None
                }
            );
        }
        assert!(matches!(
            workspace(root.join("-flag.rs")),
            Err(EditorError::NotDirectory(_))
        ));
        for name in ["", "/tmp/a", "../repo-evil/x", "a/../b", "bad\0path"] {
            assert!(matches!(
                resolve_target(&file(&dir.join("missing"), name)),
                Err(EditorError::InvalidPath)
            ));
        }
        fs::write(sibling.join("x"), "").unwrap();
        symlink(sibling.join("x"), root.join("escape")).unwrap();
        symlink(&sibling, root.join("prefix")).unwrap();
        symlink(root.join("gone"), root.join("broken")).unwrap();
        symlink(root.join("-flag.rs"), root.join("inside")).unwrap();
        assert_eq!(
            resolve_target(&file(&root, "inside")).unwrap().path,
            root.join("-flag.rs")
        );
        for name in ["escape", "prefix/x"] {
            assert!(matches!(
                resolve_target(&file(&root, name)),
                Err(EditorError::OutsideWorkspace(_))
            ));
        }
        for name in ["broken", "gone"] {
            assert!(matches!(
                resolve_target(&file(&root, name)),
                Err(EditorError::FileNotFound(..))
            ));
        }
        assert!(matches!(
            resolve_target(&file(&root, ".")),
            Err(EditorError::NotFile(_))
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plans_presets_custom_templates_and_automatic_fallbacks() {
        use ExternalEditorPreference::{Automatic, Preset};
        let dir = directory();
        for name in [
            "code",
            "code-insiders",
            "cursor",
            "zed",
            "my editor",
            "xdg-open",
        ] {
            script(&dir.join(name), "exit 0");
        }
        fs::write(dir.join("unexecutable"), "").unwrap();
        let mut env = LaunchEnvironment {
            vars: BTreeMap::from([
                ("PATH".into(), format!(":relative:{}", dir.display())),
                ("VISUAL".into(), "code-insiders --wait".into()),
                ("EDITOR".into(), "zed".into()),
            ]),
            source: LaunchEnvSource::Inherited,
        };
        let mut target = ResolvedTarget {
            path: "/a b/{line}".into(),
            line: Some(42),
        };
        let location = "/a b/{line}:42";
        for (preset, name) in [
            (EditorPreset::VsCode, "code"),
            (EditorPreset::Cursor, "cursor"),
            (EditorPreset::Zed, "zed"),
        ] {
            let cmd = plan_launch(&Preset { preset }, &target, &env).unwrap();
            assert_eq!(cmd.program, dir.join(name));
            assert_eq!(cmd.env, env.vars);
            if name == "zed" {
                assert_eq!(cmd.args, [location]);
            } else {
                assert_eq!(cmd.args, ["--goto", location]);
            }
        }
        let template = custom(r#""my editor" 'two words' "--open={path}:{line}" "+{line}""#);
        let cmd = plan_launch(&template, &target, &env).unwrap();
        assert_eq!(cmd.program, dir.join("my editor"));
        assert_eq!(cmd.args, ["two words", "--open=/a b/{line}:42", "+42"]);
        for invalid in ["", "   ", "''", "code 'unfinished"] {
            assert!(validate_custom_command(invalid).is_err());
            assert!(matches!(
                plan_launch(&custom(invalid), &target, &env),
                Err(EditorError::InvalidCustomCommand)
            ));
        }
        for invalid in ["unexecutable", "./code", "missing"] {
            assert!(matches!(
                plan_launch(&custom(invalid), &target, &env),
                Err(EditorError::ExecutableNotFound(_))
            ));
        }
        assert_eq!(
            plan_launch(&custom("code -r"), &target, &env).unwrap().args,
            ["-r", "--goto", location]
        );
        assert_eq!(
            plan_launch(&custom("'my editor' -r"), &target, &env)
                .unwrap()
                .args,
            ["-r", "/a b/{line}"]
        );
        assert_eq!(
            plan_launch(&Automatic, &target, &env).unwrap().args,
            ["--wait", "--goto", location]
        );
        for visual in ["missing", "bad '", " "] {
            env.vars.insert("VISUAL".into(), visual.into());
            let cmd = plan_launch(&Automatic, &target, &env).unwrap();
            assert_eq!(cmd.program, dir.join("zed"));
            assert_eq!(cmd.args, [location]);
        }
        env.vars.insert("EDITOR".into(), "missing".into());
        let cmd = plan_launch(&Automatic, &target, &env).unwrap();
        #[cfg(target_os = "macos")]
        assert_eq!(cmd.program, Path::new("/usr/bin/open"));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(cmd.program, dir.join("xdg-open"));
        assert_eq!(cmd.args, ["/a b/{line}"]);
        target.line = None;
        assert_eq!(
            plan_launch(&template, &target, &env).unwrap().args,
            ["two words", "--open=/a b/{line}", "+"]
        );
        assert_eq!(
            plan_launch(
                &Preset {
                    preset: EditorPreset::VsCode
                },
                &target,
                &env
            )
            .unwrap()
            .args,
            ["/a b/{line}"]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bundled_zed_cli_preserves_the_line_number() {
        let dir = directory();
        let cli = dir.join("My Apps/Zed.app/Contents/MacOS/cli");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        script(&cli, "exit 0");
        let command = format!(r#""{}" --wait"#, cli.display());
        let env = LaunchEnvironment {
            vars: BTreeMap::from([("VISUAL".into(), command.clone())]),
            source: LaunchEnvSource::Inherited,
        };
        let target = ResolvedTarget {
            path: "/repo/file name.rs".into(),
            line: Some(42),
        };
        for pref in [custom(&command), ExternalEditorPreference::Automatic] {
            let cmd = plan_launch(&pref, &target, &env).unwrap();
            assert_eq!(cmd.program, cli);
            assert_eq!(cmd.args, ["--wait", "/repo/file name.rs:42"]);
        }
        let mut args = Vec::new();
        append_target(
            &mut args,
            LineSyntax::for_preset(EditorPreset::Zed),
            &target,
        );
        assert_eq!(args, ["/repo/file name.rs:42"]);
        assert!(matches!(
            LineSyntax::infer(Path::new("/OtherZed.app/Contents/MacOS/cli")),
            LineSyntax::None
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn subprocess_receives_literal_argv() {
        let dir = directory();
        let recorder = dir.join("test editor");
        script(&recorder, r#"printf '%s\0' "$@" > "$0.args""#);
        let name = r#"中文 文件;$(id)'"-x.rs"#;
        fs::write(dir.join(name), "").unwrap();
        let command = custom(&format!(r#""{}" 'a b' '{{path}}'"#, recorder.display()));
        let mut child = start(&command, &file(&dir, name), &LaunchEnvCache::default()).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(
            fs::read(dir.join("test editor.args")).unwrap(),
            format!("a b\0{}\0", dir.join(name).display()).as_bytes()
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
