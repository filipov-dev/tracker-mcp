//! `tracker-mcp ui` — TUI профилей ([`mcp_kit::tui`]): профили и их настройки, права и
//! одобрение на macOS, регистрации в Claude Code и Codex, проверка токена в Tracker и
//! инструменты с вызовом.
//!
//! Настройки сервера через stdio меняются только здесь. В этом модуле — сервисная часть
//! ([`TrackerAdapter`]): чтение и запись `profiles.toml`, проверка настроек как при запуске
//! ([`local_options`]), состояние токена (без самого токена), проверка токена запросом к
//! API, сборка сервера и повторная регистрация. Сервер для инструментов собирается так же,
//! как `serve` через stdio, с наборами [`ProfileConfig::console_toolsets`].

use std::path::{Path, PathBuf};

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::Session;
use mcp_kit::exe::registration_path;
use mcp_kit::registrations::{self, Registration, ServerIdentity};
use mcp_kit::removed;
use mcp_kit::settings::{ProfileConfig, SettingsSpec, ToolsetChoice};
use mcp_kit::tui::{self, Field, ProfileView, ServiceAdapter};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool};
use serde_json::{Value, json};
use tracker_api::auth::{KeyringStore, TokenStore};
use tracker_mcp_core::available_toolsets;

use crate::cli::serve::{Setup, local_options};
use crate::clients::claude::{self, SystemRunner};
use crate::clients::{EXE_STEM, IDENTITY, Scope, ServerSpec, codex};
use crate::profiles::{AuthKind, ProfileRepo, ProfileSettings};
use crate::ui::CaptureUi;

const UI_HELP: &str = "\
Tabs of the selected profile:
  1 Profile   the account, the state of the token (never the token), the access and whether
              it is approved
  2 Settings  access, directories for local files, toolsets, custom tools files, request
              timeout, response limit and logs of the server
  3 Clients   where the server is registered in Claude Code and Codex, and what is wrong there
  4 Account   which Tracker user the token signs in as
  5 Tools     the tools the profile gives the agent

Settings: the right arrow moves to the rows, Enter or Space changes a row, x removes or resets \
it, r, w and d set the access level, a adds a directory, t adds a custom tools file, * turns on \
all toolsets and 0 the default ones, u undoes the changes, s saves them. The settings take \
effect after the MCP client restarts. On macOS, saving more access than was approved asks for \
Touch ID or the macOS password; access that is not approved does not take effect.

Clients: f registers the selected entry again as `tracker-mcp serve --profile <profile>`.

The HTTP server is not shown here: its settings are in the file of `serve --http-config`.";

#[derive(Debug, Clone, Args)]
#[command(after_help = UI_HELP)]
pub struct UiArgs {}

pub async fn run(_args: UiArgs) -> anyhow::Result<()> {
    let adapter = TrackerAdapter {
        repo: ProfileRepo::open_default()?,
        tokens: &KeyringStore,
        exe: registration_path()
            .map_err(|err| anyhow!("cannot determine the path of tracker-mcp: {err}"))?,
        codex_home: codex::default_codex_home().ok(),
    };
    tui::run(&adapter).await.map_err(|err| anyhow!(err))
}

/// Сервисная часть TUI для Tracker.
pub struct TrackerAdapter<'a> {
    pub repo: ProfileRepo,
    pub tokens: &'a dyn TokenStore,
    /// Путь к бинарнику для повторной регистрации.
    pub exe: PathBuf,
    /// `$CODEX_HOME`; `None` — не определить (тогда Codex не регистрируется заново).
    pub codex_home: Option<PathBuf>,
}

impl TrackerAdapter<'_> {
    fn settings_of(&self, profile: &str) -> Result<ProfileSettings, String> {
        self.repo
            .get_or_default(profile)
            .map_err(|err| format!("{err:#}"))
    }

    async fn session(&self, profile: &str) -> Result<Session, String> {
        let settings = self.settings_of(profile)?.for_console();
        let approvals = approval::platform_store(EXE_STEM);
        let server = Setup::load(
            profile,
            &settings,
            &self.repo,
            self.tokens,
            approvals.as_deref(),
        )
        .and_then(Setup::server)
        .map_err(|err| format!("{err:#}"))?;
        Session::start(server).await.map_err(|err| err.to_string())
    }

    fn profile_fields(&self, name: &str, settings: &ProfileSettings) -> Vec<Field> {
        let (auth, token) = match settings.auth {
            AuthKind::Oauth => (
                "OAuth token".to_owned(),
                match self.tokens.contains(name) {
                    Ok(true) => "stored in the system keychain".to_owned(),
                    Ok(false) => {
                        format!("missing: run `tracker-mcp auth login --profile {name}`")
                    }
                    Err(err) => format!("cannot check the keychain: {err}"),
                },
            ),
            AuthKind::Iam => (
                match settings.yc_command() {
                    Ok(command) => format!("Yandex Cloud IAM token from `{}`", command.display()),
                    Err(err) => format!("IAM, invalid yc settings: {err:#}"),
                },
                "not stored; obtained from yc when needed".to_owned(),
            ),
        };
        let org = settings.org.as_ref().map_or_else(
            || format!("not set: run `tracker-mcp auth login --profile {name}`"),
            ToString::to_string,
        );
        vec![
            Field::new("Auth", auth),
            Field::new("Token", token),
            Field::new("Organization", org),
            Field::new(
                "OAuth app",
                settings
                    .client_id
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |id| format!("ClientID {id}")),
            ),
            Field::new(
                "Connected to",
                settings.client.clone().unwrap_or_else(|| "-".into()),
            ),
        ]
    }
}

impl ServiceAdapter for TrackerAdapter<'_> {
    fn bin(&self) -> &str {
        EXE_STEM
    }

    fn service_name(&self) -> &str {
        "Yandex Tracker"
    }

    fn identity(&self) -> ServerIdentity<'_> {
        IDENTITY
    }

    fn load_profiles(&self) -> Result<Vec<ProfileView>, String> {
        let profiles = self.repo.list().map_err(|err| format!("{err:#}"))?;
        Ok(profiles
            .iter()
            .map(|(name, settings)| ProfileView {
                name: name.clone(),
                config: settings.config(),
                fields: self.profile_fields(name, settings),
            })
            .collect())
    }

    fn settings(&self) -> SettingsSpec {
        SettingsSpec {
            toolsets: available_toolsets()
                .into_iter()
                .map(|toolset| ToolsetChoice {
                    slug: toolset.slug.to_owned(),
                    description: toolset.description.to_owned(),
                    default: toolset.default,
                })
                .collect(),
            dynamic_toolsets: true,
            grants: Vec::new(),
        }
    }

    fn check_config(&self, config: &ProfileConfig) -> Result<(), String> {
        local_options(config, &self.repo)
            .map(|_| ())
            .map_err(|err| format!("{err:#}"))
    }

    fn save_config(&self, profile: &str, config: &ProfileConfig) -> Result<(), String> {
        let mut settings = self.settings_of(profile)?;
        settings.set_config(config);
        self.repo
            .upsert(profile, settings)
            .map_err(|err| format!("{err:#}"))
    }

    async fn check_account(&self, profile: &str) -> Result<Vec<Field>, String> {
        let settings = self.settings_of(profile)?;
        let session = self.session(profile).await?;
        let arguments = object(json!({
            "method": "GET",
            "path": "/v3/myself",
            "jq": "{login, display}",
        }));
        let user = match session.call("api_request", arguments).await {
            Ok(result) => user_text(&result),
            Err(err) => format!("failed: {err}"),
        };
        session.close().await;
        Ok(account_fields(&settings, user))
    }

    async fn tools(&self, profile: &str) -> Result<Vec<Tool>, String> {
        let session = self.session(profile).await?;
        let tools = session.tools().await.map_err(|err| err.to_string());
        session.close().await;
        tools
    }

    async fn call_tool(
        &self,
        profile: &str,
        tool: &str,
        arguments: JsonObject,
    ) -> Result<CallToolResult, String> {
        let session = self.session(profile).await?;
        let result = session
            .call(tool, arguments)
            .await
            .map_err(|err| err.to_string());
        session.close().await;
        result
    }

    fn reregister(&self, registration: &Registration) -> Result<String, String> {
        reregister(
            registration,
            &self.exe,
            self.codex_home.as_deref(),
            std::env::current_dir().ok().as_deref(),
        )
    }
}

/// Ответ кабинета: тип авторизации, организация, пользователь токена и где смотреть права.
fn account_fields(settings: &ProfileSettings, user: String) -> Vec<Field> {
    let auth = match settings.auth {
        AuthKind::Oauth => "OAuth token",
        AuthKind::Iam => "Yandex Cloud IAM token (yc)",
    };
    let org = settings
        .org
        .as_ref()
        .map_or_else(|| "not set".to_owned(), ToString::to_string);
    let permissions = match settings.auth {
        AuthKind::Oauth => {
            "Tracker does not report the token's OAuth permissions: see the application at \
             oauth.yandex.ru (tracker:read, tracker:write) and the user's roles in Tracker"
        }
        AuthKind::Iam => {
            "the roles of the Yandex Cloud account in the organization and its rights in Tracker"
        }
    };
    vec![
        Field::new("Auth", auth),
        Field::new("Organization", org),
        Field::new("User", user),
        Field::new("Permissions", permissions),
    ]
}

/// Пользователь токена из ответа `GET /v3/myself` (после фильтра `{login, display}`) или
/// первая строка ошибки.
fn user_text(result: &CallToolResult) -> String {
    let text = result
        .content
        .iter()
        .find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if result.is_error == Some(true) {
        let first = text.lines().next().unwrap_or("error");
        let first: String = first.chars().take(160).collect();
        return format!("check failed: {first}");
    }
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
    match (field("login"), field("display")) {
        (Some(login), Some(display)) if display != login => format!("{login} ({display})"),
        (Some(login), _) => login,
        (None, Some(display)) => display,
        (None, None) => "signed in (no login in the response)".to_owned(),
    }
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

/// Регистрирует запись заново: `serve --profile <профиль>` и путь к текущему бинарнику; имя,
/// область и окружение остаются. Если так записать нельзя, ошибка говорит, что сделать
/// руками. Удалённые флаги записи перечисляются: профиль мог не содержать этих настроек.
fn reregister(
    registration: &Registration,
    exe: &Path,
    codex_home: Option<&Path>,
    cwd: Option<&Path>,
) -> Result<String, String> {
    let name = &registration.name;
    if !registration.is_stdio_serve() {
        return Err(format!(
            "`{name}` does not run `tracker-mcp serve` over stdio; change it by hand"
        ));
    }
    // Аргументы новой записи — [`Registration::repaired_args`].
    let spec = ServerSpec::new(name, exe, &registration.serve.profile)
        .map_err(|err| format!("{err:#}"))?;
    let removed = if registration.serve.removed.is_empty() {
        String::new()
    } else {
        format!(
            ". Removed options: {}. Check them on tab 2 (Settings): the profile may not have \
             these settings",
            removed::describe(&registration.serve.removed)
        )
    };
    let by_hand = |reason: &str| {
        format!(
            "`{name}` {reason}; change its command there by hand to `{}`{removed}",
            spec.display()
        )
    };

    let mut ui = CaptureUi::default();
    let done = match registration.client {
        registrations::Client::ClaudeCode => {
            let scope = match &registration.scope {
                registrations::Scope::User => Scope::User,
                registrations::Scope::Project(dir) if Some(dir.as_path()) == cwd => Scope::Project,
                other => return Err(by_hand(&format!("is registered for {other}"))),
            };
            // `claude mcp` заменяет запись целиком, а значения переменных программа не читает
            // и в аргументы не передаёт.
            if !registration.env_names.is_empty() {
                return Err(by_hand(&format!(
                    "has environment variables ({}) that a new registration would lose",
                    registration.env_names.join(", ")
                )));
            }
            claude::register(&mut SystemRunner, &mut ui, scope, &spec, true)
        }
        registrations::Client::Codex => {
            let home = codex_home.ok_or("cannot determine $CODEX_HOME")?;
            codex::register(&mut ui, home, &spec, true)
        }
    }
    .map_err(|err| format!("{err:#}"))?;
    if !done {
        return Err(ui
            .lines
            .last()
            .cloned()
            .unwrap_or_else(|| "not changed".into()));
    }
    Ok(format!(
        "{} now runs `{}` as `{name}`; restart the client to pick it up{removed}",
        registration.client.display_name(),
        spec.display(),
    ))
}

#[cfg(test)]
mod tests {
    use mcp_kit::settings::Limits;
    use mcp_kit::{AccessLevel, ProfileAccess};
    use tracker_api::auth::MemoryStore;
    use tracker_api::{ApiToken, OrgKind, Organization};

    use super::*;
    use crate::clients::TEST_EXE;
    use crate::profiles::DEFAULT_PROFILE;

    fn adapter<'a>(dir: &Path, tokens: &'a MemoryStore) -> TrackerAdapter<'a> {
        TrackerAdapter {
            repo: ProfileRepo::in_dir(dir.join("config")),
            tokens,
            exe: PathBuf::from(TEST_EXE),
            codex_home: Some(dir.join("codex")),
        }
    }

    #[test]
    fn shows_profiles_without_the_token_and_saves_settings() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = MemoryStore::new();
        tokens
            .set("work", &ApiToken::new("tui-secret-token"))
            .unwrap();
        let adapter = adapter(dir.path(), &tokens);
        adapter
            .repo
            .upsert(
                "work",
                ProfileSettings {
                    allow_write: true,
                    org: Some(Organization::new(OrgKind::Yandex360, "42").unwrap()),
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        adapter
            .repo
            .upsert(
                "fed",
                ProfileSettings {
                    auth: AuthKind::Iam,
                    yc_profile: Some("corp".into()),
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        adapter
            .repo
            .upsert("empty", ProfileSettings::default())
            .unwrap();

        let profiles = adapter.load_profiles().unwrap();
        assert_eq!(profiles.len(), 3);
        let work = profiles.iter().find(|p| p.name == "work").unwrap();
        assert_eq!(work.config.access.level, AccessLevel::Write);
        let text = format!("{:?}", work.fields);
        assert!(text.contains("stored in the system keychain"), "{text}");
        assert!(text.contains("X-Org-ID"), "{text}");
        assert!(!text.contains("tui-secret-token"), "{text}");
        let fed = profiles.iter().find(|p| p.name == "fed").unwrap();
        let text = format!("{:?}", fed.fields);
        assert!(
            text.contains("yc iam create-token --profile corp"),
            "{text}"
        );
        assert!(text.contains("not stored"), "{text}");
        let empty = profiles.iter().find(|p| p.name == "empty").unwrap();
        assert!(format!("{:?}", empty.fields).contains("auth login --profile empty"));

        let config = ProfileConfig {
            access: ProfileAccess::new(
                AccessLevel::Destructive,
                vec![dir.path().canonicalize().unwrap()],
            ),
            toolsets: vec!["boards".into()],
            dynamic_toolsets: true,
            tools_file: vec![dir.path().join("team.toml")],
            limits: Limits {
                timeout: Some(5),
                max_response_bytes: Some(1000),
                log_level: Some("debug".into()),
            },
        };
        adapter.save_config("work", &config).unwrap();
        let saved = adapter.repo.get("work").unwrap().unwrap();
        assert_eq!(saved.config(), config);
        // Учётная запись профиля не тронута.
        assert!(saved.org.is_some());
    }

    /// Проверка до сохранения та же, что при запуске, и не требует ни профиля, ни токена.
    #[test]
    fn settings_are_checked_like_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let tokens = MemoryStore::new();
        let adapter = adapter(&root, &tokens);
        let tool = |name: &str| {
            format!(
                "[[tools]]\nname = \"{name}\"\ndescription = \"d\"\noperation = \"get_issue\"\n"
            )
        };
        let team = root.join("team.toml");
        std::fs::write(&team, tool("team_issue")).unwrap();
        let config = ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Write, vec![root.clone()]),
            toolsets: vec!["all".into()],
            tools_file: vec![team.clone()],
            ..ProfileConfig::default()
        };
        adapter.check_config(&config).unwrap();

        let error = |config: &ProfileConfig| adapter.check_config(config).unwrap_err();
        let err = error(&ProfileConfig {
            toolsets: vec!["repos".into()],
            ..config.clone()
        });
        assert!(err.contains("unknown toolset `repos`"), "{err}");
        let err = error(&ProfileConfig {
            limits: Limits {
                log_level: Some("tracker=loud".into()),
                ..Limits::default()
            },
            ..config.clone()
        });
        assert!(err.contains("`log_level`"), "{err}");
        error(&ProfileConfig {
            access: ProfileAccess::new(AccessLevel::Read, vec![root.join("missing")]),
            ..config.clone()
        });
        // Имена проверяются вместе с `tools.toml` пользователя.
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/tools.toml"), tool("team_issue")).unwrap();
        let err = error(&config);
        assert!(err.contains("defined more than once"), "{err}");
        std::fs::remove_file(&team).unwrap();
        let err = error(&config);
        assert!(err.contains("cannot read"), "{err}");
    }

    #[test]
    fn settings_offer_every_toolset() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = MemoryStore::new();
        let spec = adapter(dir.path(), &tokens).settings();
        assert_eq!(spec.toolsets.len(), tracker_api::spec::toolsets().len());
        let defaults: Vec<&str> = spec
            .toolsets
            .iter()
            .filter(|toolset| toolset.default)
            .map(|toolset| toolset.slug.as_str())
            .collect();
        assert_eq!(defaults.len(), tracker_mcp_core::DEFAULT_TOOLSETS.len());
        assert!(spec.dynamic_toolsets && spec.grants.is_empty());
    }

    #[test]
    fn user_and_account_fields_are_short() {
        let ok = CallToolResult::success(vec![ContentBlock::text(
            r#"{"login": "robot", "display": "Robot R."}"#,
        )]);
        assert_eq!(user_text(&ok), "robot (Robot R.)");
        let same = CallToolResult::success(vec![ContentBlock::text(
            r#"{"login": "robot", "display": "robot"}"#,
        )]);
        assert_eq!(user_text(&same), "robot");
        let err = CallToolResult::error(vec![ContentBlock::text(
            "Tracker returned 401 Unauthorized\nmore",
        )]);
        assert_eq!(
            user_text(&err),
            "check failed: Tracker returned 401 Unauthorized"
        );
        let fields = account_fields(
            &ProfileSettings {
                org: Some(Organization::new(OrgKind::Cloud, "c1").unwrap()),
                ..ProfileSettings::default()
            },
            "robot".into(),
        );
        let text = format!("{fields:?}");
        assert!(text.contains("OAuth token"), "{text}");
        assert!(text.contains("X-Cloud-Org-ID"), "{text}");
        assert!(text.contains("tracker:write"), "{text}");
    }

    /// Запрос `check_account` через настоящий сервер с правами профиля, API — wiremock.
    #[tokio::test]
    async fn account_request_shows_the_tokens_user() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v3/myself"))
            .and(header("authorization", "OAuth tui-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "login": "robot",
                "display": "Robot",
                "email": "robot@example.com"
            })))
            .expect(1)
            .mount(&api)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let tokens = MemoryStore::new();
        tokens.set("work", &ApiToken::new("tui-token")).unwrap();
        let adapter = adapter(dir.path(), &tokens);
        adapter
            .repo
            .upsert(
                "work",
                ProfileSettings {
                    org: Some(Organization::new(OrgKind::Yandex360, "42").unwrap()),
                    ..ProfileSettings::default()
                },
            )
            .unwrap();
        // Сервер как у `check_account`, но с адресом wiremock и `jq` в процессе.
        let settings = adapter.settings_of("work").unwrap().for_console();
        let mut setup = Setup::load("work", &settings, &adapter.repo, &tokens, None).unwrap();
        setup.client.base_url = api.uri().parse().unwrap();
        setup.options.jq = tracker_mcp_core::JqRunner::in_process();
        let session = Session::start(setup.server().unwrap()).await.unwrap();
        let result = session
            .call(
                "api_request",
                object(json!({"method": "GET", "path": "/v3/myself", "jq": "{login, display}"})),
            )
            .await
            .unwrap();
        session.close().await;
        assert_eq!(user_text(&result), "robot (Robot)");
    }

    fn registration(
        client: registrations::Client,
        scope: registrations::Scope,
        args: &[&str],
    ) -> Registration {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        Registration {
            client,
            scope,
            name: "tracker".into(),
            command: PathBuf::from(TEST_EXE),
            serve: registrations::parse_serve(&args, None, DEFAULT_PROFILE),
            args,
            env_names: vec![],
            enabled: true,
        }
    }

    #[test]
    fn reregisters_codex_with_the_profile_only() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("codex");
        std::fs::create_dir_all(&home).unwrap();
        let args = [
            "serve",
            "--profile",
            "work",
            "--allow-write",
            "--toolsets",
            "issues",
        ];
        std::fs::write(
            codex::config_path(&home),
            format!(
                "[mcp_servers.tracker]\ncommand = {TEST_EXE:?}\nargs = {args:?}\n\
                 tool_timeout_sec = 30\n\n[mcp_servers.tracker.env]\nRUST_LOG = \"info\"\n"
            ),
        )
        .unwrap();
        let mut reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            &args,
        );
        reg.env_names = vec!["RUST_LOG".into()];
        let message = reregister(&reg, Path::new(TEST_EXE), Some(&home), None).unwrap();
        assert!(message.contains("Codex now runs"), "{message}");
        assert!(
            message.contains("Removed options: `--allow-write`, `--toolsets issues`"),
            "{message}"
        );
        assert!(message.contains("tab 2 (Settings)"), "{message}");
        let text = std::fs::read_to_string(codex::config_path(&home)).unwrap();
        assert!(
            text.contains(&format!("args = {:?}\n", reg.repaired_args())),
            "{text}"
        );
        // Остальное в записи осталось.
        assert!(text.contains("tool_timeout_sec = 30"), "{text}");
        assert!(text.contains("RUST_LOG = \"info\""), "{text}");

        let reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            &["serve", "--profile", "work"],
        );
        let message = reregister(&reg, Path::new(TEST_EXE), Some(&home), None).unwrap();
        assert!(!message.contains("Removed options"), "{message}");

        // Запись в виде встроенной таблицы тоже не теряет остальные поля.
        std::fs::write(
            codex::config_path(&home),
            "[mcp_servers]\ntracker = { command = \"tracker-mcp\", env = { RUST_LOG = \"info\" } }\n",
        )
        .unwrap();
        reregister(&reg, Path::new(TEST_EXE), Some(&home), None).unwrap();
        let text = std::fs::read_to_string(codex::config_path(&home)).unwrap();
        let found = registrations::codex_toml(&text, &IDENTITY).unwrap();
        assert_eq!(found.len(), 1, "{text}");
        assert_eq!(found[0].command, Path::new(TEST_EXE));
        assert_eq!(found[0].args, reg.repaired_args());
        assert!(text.contains("RUST_LOG = \"info\""), "{text}");
    }

    /// Записи, которые программа не меняет: инструкция с новой командой.
    #[test]
    fn other_registrations_are_changed_by_hand() {
        let here = Path::new(if cfg!(windows) { r"C:\here" } else { "/here" });
        let elsewhere = if cfg!(windows) {
            r"C:\elsewhere"
        } else {
            "/elsewhere"
        };
        let claude = |scope| {
            registration(
                registrations::Client::ClaudeCode,
                scope,
                &["serve", "--profile", "work", "--allow-write"],
            )
        };
        let mut with_env = claude(registrations::Scope::User);
        with_env.env_names = vec!["RUST_LOG".into()];
        for (reg, reason) in [
            (
                claude(registrations::Scope::Project(elsewhere.into())),
                elsewhere,
            ),
            (claude(registrations::Scope::Local(here.into())), "local"),
            (with_env, "RUST_LOG"),
        ] {
            let err = reregister(&reg, Path::new(TEST_EXE), None, Some(here)).unwrap_err();
            assert!(err.contains(reason), "{err}");
            assert!(err.contains("serve --profile work`"), "{err}");
            assert!(err.contains("Removed options: `--allow-write`"), "{err}");
            assert!(err.contains("tab 2 (Settings)"), "{err}");
        }

        let reg = registration(
            registrations::Client::Codex,
            registrations::Scope::User,
            &["serve", "--http", "--allow-write"],
        );
        let err = reregister(&reg, Path::new(TEST_EXE), None, None).unwrap_err();
        assert!(err.contains("by hand"), "{err}");
    }

    #[test]
    fn identity_matches_own_registrations() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = MemoryStore::new();
        let adapter = adapter(dir.path(), &tokens);
        let found = registrations::codex_toml(
            &format!(
                "[mcp_servers.tracker]\ncommand = {TEST_EXE:?}\nargs = [\"serve\", \"--profile\", \"codex\", \"--allow-write\"]\n\n[mcp_servers.other]\ncommand = \"/usr/bin/node\"\nargs = []\n"
            ),
            &adapter.identity(),
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].serve.profile, "codex");
        assert_eq!(found[0].serve.removed, ["--allow-write"]);
    }
}
