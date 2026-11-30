//! Аргументы командной строки настоящим бинарником: удалённые флаги и конфликт параметров
//! `serve`. Ни профиль, ни системное хранилище до этих ошибок не читаются.

use std::process::{Command, Output, Stdio};

/// Запускает бинарник с пустым каталогом настроек и закрытым stdin.
fn run(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_tracker-mcp"))
        .args(args)
        .env("TRACKER_MCP_CONFIG_DIR", dir.path())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn removed_options_are_explained() {
    for (args, hint) in [
        // Прежняя регистрация клиента.
        (
            &["serve", "--profile", "codex", "--allow-write"][..],
            "tracker-mcp ui",
        ),
        // Прежний запуск HTTP-сервера.
        (
            &["serve", "--http", "--listen", "127.0.0.1:0"][..],
            "--http-config",
        ),
        (&["call", "--toolsets", "issues"][..], "tracker-mcp ui"),
        (&["connect", "codex", "--allow-write"][..], "tracker-mcp ui"),
    ] {
        let output = run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(hint), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn http_config_excludes_the_profile() {
    let output = run(&["serve", "--http-config", "http.toml", "--profile", "ci"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("cannot be used with"), "{stderr}");
}
