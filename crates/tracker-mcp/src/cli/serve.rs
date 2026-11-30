//! `tracker-mcp serve` — запуск MCP-сервера через stdio или HTTP (`--http-config`).
//!
//! stdio: stdout занят протоколом MCP, всё остальное (логи, ошибки запуска) — только в stderr.
//! Всё берётся из профиля. Токен: OAuth — из системного хранилища, IAM — от
//! `yc iam create-token` (обновляется по сроку, только в памяти); переменные окружения его не
//! задают. Организация и настройки сервера — из `profiles.toml`, их меняет `tracker-mcp ui`.
//! На macOS права сверх чтения ещё и должны быть одобрены владельцем
//! ([`mcp_kit::approval`]).
//!
//! HTTP ([`http_server`]): все настройки — в одном файле ([`mcp_kit::http`]). Профилей и
//! хранилища нет: токен (и организация, если её не задаёт файл) приходит в заголовках каждого
//! запроса агента и нигде не сохраняется, локальные файлы выключены. Права профиля и
//! одобрение здесь не применяются: своего токена у сервера нет, а доступ агента ограничивает
//! токен, который он сам присылает.
//!
//! Настройки проверяет [`local_options`]: она же проверяет их в `ui` перед сохранением и в
//! `auth status`. Фильтры `jq` выполняются в дочернем процессе этого бинарника
//! ([`crate::cli::jq_worker`]).

mod http_server;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use clap::Args;
use mcp_kit::approval::{self, ApprovalStore};
use mcp_kit::http::{HttpConfig, HttpSpec};
use mcp_kit::settings::{Limits, ProfileConfig};
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use serde::Deserialize;
use tracing_subscriber::EnvFilter;
use tracker_api::auth::{KeyringStore, TokenStore};
use tracker_api::executor::{ApiClient, ClientConfig, Credentials, OrgId};
use tracker_api::iam::IamTokens;
use tracker_api::{AccessLevel, OrgKind, Organization};
use tracker_mcp_core::{FilePolicy, ServerOptions, TrackerServer, normalize_toolsets};

use crate::cli::{jq_worker, tools};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, ProfileAuth, ProfileRepo, ProfileSettings, load_account};

/// Уровень логов в stderr, если его не задают ни настройки, ни `RUST_LOG`.
pub const DEFAULT_LOG_LEVEL: &str = "warn";

#[derive(Debug, Clone, Args)]
#[command(after_help = "\
Over stdio (the default) the server takes everything from the profile: the token from the \
system keychain (or Yandex Cloud IAM tokens from yc), the organization and the settings from \
profiles.toml. `tracker-mcp auth login` stores the token and the organization. The settings \
(access, directories for local files, toolsets, custom tools files, timeout, response limit, \
logs) are changed only in `tracker-mcp ui` and take effect after the MCP client restarts; \
`tracker-mcp auth status` shows them. On macOS, access above read-only takes effect only after \
the owner approved it in `ui` (Touch ID or the macOS password); without the approval the \
server runs read-only and says so in stderr.

Local files: file arguments of tools (uploads, `save_to` for downloads) must be inside the \
server's working directory (unless it is the filesystem root or the home directory), the system \
temp directory, or a directory of the profile. The temp directory is allowed for scratch files \
and downloads; other programs share it, so keep nothing private there. Paths are checked after \
resolving `..` and symbolic links, and existing files are never overwritten.

Logs go to stderr (stdout carries the MCP protocol). The level comes from the settings, \
otherwise from RUST_LOG, otherwise `warn`.

Over HTTP (--http-config) all the settings are in one TOML file. Every field is optional:
  listen = \"127.0.0.1:8766\"            # MCP is at /mcp, the health check at /health
  allowed_hosts = [\"mcp.example.com\"]  # Host values besides loopback and the listen address
  allowed_origins = []                 # browser Origins; requests without Origin are allowed
  access = \"read\"                      # read, write or destructive
  toolsets = [\"issues\", \"queues\"]      # or [\"all\"]
  tools_file = [\"/etc/tracker-mcp/tools.toml\"]  # custom tools
  org_id = \"12345\"                     # bind to a Yandex 360 organization, or cloud_org_id
  timeout = 60                         # seconds per API request
  max_response_bytes = 262144
  max_request_bytes = 1048576
  log_level = \"warn\"
There are no profiles and no stored tokens: every request must carry the agent's Tracker token \
in `Authorization: OAuth <token>` (OAuth token) or `Authorization: Bearer <token>` (Yandex \
Cloud IAM token), and the organization in `X-Org-ID` or `X-Cloud-Org-ID` unless the file sets \
it. Local files are disabled. Outside loopback, put the server behind a TLS reverse proxy.")]
pub struct ServeArgs {
    /// Profile with the account and the settings of the server [default: default].
    #[arg(long, conflicts_with = "http_config")]
    pub profile: Option<String>,
    /// Serve MCP over HTTP instead of stdio, with the settings from this TOML file.
    #[arg(long, value_name = "FILE")]
    pub http_config: Option<PathBuf>,
}

pub async fn run(args: ServeArgs) -> anyhow::Result<()> {
    match &args.http_config {
        Some(path) => run_http(path).await,
        None => run_stdio(args.profile.as_deref().unwrap_or(DEFAULT_PROFILE)).await,
    }
}

async fn run_stdio(profile: &str) -> anyhow::Result<()> {
    let repo = ProfileRepo::open_default()?;
    let settings = repo.get_or_default(profile)?;
    init_logging(settings.log_level.as_deref())?;
    let approvals = approval::platform_store(EXE_STEM);
    let setup = Setup::load(
        profile,
        &settings,
        &repo,
        &KeyringStore,
        approvals.as_deref(),
    )?;
    if let Some(warning) = &setup.warning {
        eprintln!("tracker-mcp: {warning}");
    }
    tracing::info!(
        profile,
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        dynamic_toolsets = setup.options.dynamic_toolsets,
        custom_tools = setup.options.custom_tools.len(),
        roots = %setup.files.describe_roots(),
        "запуск MCP-сервера Tracker"
    );
    let running = setup
        .server()?
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    running.waiting().await.context("MCP server task failed")?;
    Ok(())
}

async fn run_http(path: &Path) -> anyhow::Result<()> {
    let config = HttpConfig::load(path, &HTTP_SPEC)?;
    init_logging(config.config.limits.log_level.as_deref())?;
    let setup = HttpSetup::new(config)?;
    tracing::info!(
        access = ?setup.options.max_access,
        toolsets = ?setup.options.toolsets,
        custom_tools = setup.options.custom_tools.len(),
        "настройки MCP-сервера Tracker (HTTP)"
    );
    let listen = setup.listen;
    let (server, http) = setup.server()?;
    http_server::run(server, listen, http).await
}

/// Фильтр логов: из настроек, иначе `RUST_LOG`, иначе [`DEFAULT_LOG_LEVEL`].
fn log_filter(level: Option<&str>) -> anyhow::Result<EnvFilter> {
    match level {
        Some(level) => {
            EnvFilter::try_new(level).map_err(|err| anyhow!("invalid `log_level` `{level}`: {err}"))
        }
        None => {
            Ok(EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_LEVEL)))
        }
    }
}

/// Логи — только в stderr: stdout занят протоколом MCP.
pub fn init_logging(level: Option<&str>) -> anyhow::Result<()> {
    // Повторная инициализация (тесты) не ошибка: остаётся первый подписчик.
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_env_filter(log_filter(level)?)
        .try_init();
    Ok(())
}

/// Уровень доступа ядра по уровню из mcp-kit.
pub fn api_level(level: mcp_kit::AccessLevel) -> AccessLevel {
    match level {
        mcp_kit::AccessLevel::Read => AccessLevel::Read,
        mcp_kit::AccessLevel::Write => AccessLevel::Write,
        mcp_kit::AccessLevel::Destructive => AccessLevel::Destructive,
    }
}

/// Настройки ядра, общие для stdio и HTTP. `user_tools` — файл пользователя `tools.toml`
/// (только stdio).
fn server_options(
    config: &ProfileConfig,
    user_tools: Option<&Path>,
) -> anyhow::Result<ServerOptions> {
    let toolsets = normalize_toolsets(&config.toolsets).map_err(|err| anyhow!(err))?;
    Ok(ServerOptions {
        max_access: api_level(config.access.level),
        toolsets: (!toolsets.is_empty()).then_some(toolsets),
        dynamic_toolsets: config.dynamic_toolsets,
        custom_tools: tools::load(user_tools, &config.tools_file)?,
        jq: jq_worker::current_runner(),
        ..ServerOptions::default()
    })
}

/// Настройки ядра и политика файлов stdio-сервера. Ошибка — с такими настройками сервер не
/// запустится. Сеть, токен и одобрение не нужны.
pub fn local_options(
    config: &ProfileConfig,
    repo: &ProfileRepo,
) -> anyhow::Result<(ServerOptions, FilePolicy)> {
    config.validate().map_err(|err| anyhow!(err))?;
    log_filter(config.limits.log_level.as_deref())?;
    let options = server_options(config, Some(&tools::user_tools_file(repo)))?;
    let access = config.access.canonicalized()?;
    let files = FilePolicy::with_defaults(&access.allow_path).map_err(|err| anyhow!(err))?;
    Ok((options, files))
}

/// Настройки клиента API.
fn client_config(
    credentials: Option<Credentials>,
    org: Option<OrgId>,
    limits: &Limits,
) -> anyhow::Result<ClientConfig> {
    let mut client = ClientConfig::new(credentials, org)
        .map_err(|err| anyhow!("cannot configure the Tracker API client: {err}"))?;
    client.timeout = Duration::from_secs(limits.timeout_secs());
    client.max_response_bytes = limits.response_bytes();
    Ok(client)
}

fn api_client(config: ClientConfig) -> anyhow::Result<ApiClient> {
    ApiClient::new(config).map_err(|err| anyhow!("cannot create the Tracker API client: {err}"))
}

/// Всё, что нужно для запуска сервера профиля: настройки ядра, политика файлов и клиент API.
pub struct Setup {
    pub options: ServerOptions,
    pub files: FilePolicy,
    pub client: ClientConfig,
    /// Предупреждение для stderr: права профиля урезаны до одобренных (macOS).
    pub warning: Option<String>,
}

impl Setup {
    /// Собирает сервер профиля `profile` с настройками `settings` (токен — из `store`,
    /// одобренные права — из `approvals`). `call` и `ui` передают сюда
    /// [`ProfileSettings::for_console`].
    pub fn load(
        profile: &str,
        settings: &ProfileSettings,
        repo: &ProfileRepo,
        store: &dyn TokenStore,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        let mut config = settings.config();
        let invalid = || format!("invalid settings of profile `{profile}`");
        let verified =
            approval::verify(approvals, profile, &config.access).with_context(invalid)?;
        let warning = verified.warning(EXE_STEM, profile);
        config.access = verified.effective;
        let (mut options, files) = local_options(&config, repo).with_context(invalid)?;
        options.profile = Some(profile.to_owned());

        let (org, auth) = load_account(profile, settings, store)
            .with_context(|| format!("cannot load profile `{profile}`"))?;
        let (credentials, iam) = match auth {
            ProfileAuth::OAuth(token) => (Some(Credentials::oauth(token)), None),
            ProfileAuth::Iam(command) => (None, Some(Arc::new(IamTokens::new(command)))),
        };
        let mut client = client_config(credentials, Some(OrgId::from(&org)), &config.limits)?;
        client.iam = iam;
        Ok(Self {
            options,
            files,
            client,
            warning,
        })
    }

    pub fn server(self) -> anyhow::Result<TrackerServer> {
        TrackerServer::new(api_client(self.client)?, self.options, self.files)
            .map_err(|err| anyhow!(err))
    }
}

/// Что есть в файле HTTP-сервера кроме общего: своих токенов доступа нет (клиент присылает
/// токен Tracker), локальные файлы недоступны.
const HTTP_SPEC: HttpSpec = HttpSpec {
    tokens: false,
    token_options: &[],
    files: false,
};

/// Поля Tracker в файле HTTP-сервера: организация, за которой он закреплён.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpFields {
    org_id: Option<String>,
    cloud_org_id: Option<String>,
}

impl HttpFields {
    /// Организация сервера. Значение в текст ошибки не попадает.
    fn org(&self) -> anyhow::Result<Option<OrgId>> {
        let (kind, id, field) = match (&self.org_id, &self.cloud_org_id) {
            (Some(_), Some(_)) => bail!("`org_id` and `cloud_org_id` cannot be used together"),
            (Some(id), None) => (OrgKind::Yandex360, id, "org_id"),
            (None, Some(id)) => (OrgKind::Cloud, id, "cloud_org_id"),
            (None, None) => return Ok(None),
        };
        let org = Organization::new(kind, id).map_err(|err| anyhow!("`{field}`: {err}"))?;
        Ok(Some(OrgId::from(&org)))
    }
}

/// Всё, что нужно для HTTP-режима: только из файла, без профиля и хранилища.
pub struct HttpSetup {
    pub options: ServerOptions,
    /// Настройки общего клиента API — без токена и организации: на каждый вызов ядро делает
    /// копию клиента с данными запроса агента.
    pub client: ClientConfig,
    pub listen: SocketAddr,
    pub http: http_server::HttpOptions,
}

impl HttpSetup {
    pub fn new(config: HttpConfig<HttpFields>) -> anyhow::Result<Self> {
        let options = ServerOptions {
            // Сервер не на машине агента: файловых инструментов нет, инструкции — для HTTP.
            local_machine: false,
            // Файл пользователя `tools.toml` здесь не читается.
            ..server_options(&config.config, None)?
        };
        let listen = match config.listen {
            Some(listen) => listen,
            None => http_server::DEFAULT_LISTEN
                .parse()
                .context("invalid default listen address")?,
        };
        let http = http_server::HttpOptions {
            allowed_hosts: http_server::allowed_hosts(listen, &config.allowed_hosts),
            org: config.service.org()?,
            allowed_origins: config.allowed_origins,
            max_request_bytes: config
                .max_request_bytes
                .unwrap_or(http_server::DEFAULT_MAX_REQUEST_BYTES),
        };
        Ok(Self {
            options,
            // Токен и организацию в каждый вызов подставляет слой HTTP.
            client: client_config(None, None, &config.config.limits)?,
            listen,
            http,
        })
    }

    pub fn server(self) -> anyhow::Result<(TrackerServer, http_server::HttpOptions)> {
        let server = TrackerServer::with_token_source(
            api_client(self.client)?,
            self.options,
            FilePolicy::disabled(),
            http_server::token_source(),
        )
        .map_err(|err| anyhow!(err))?;
        Ok((server, self.http))
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use mcp_kit::ProfileAccess;
    use mcp_kit::approval::testing::MemoryStore as MemoryApprovals;
    use rmcp::model::CallToolRequestParams;
    use serde_json::json;
    use tracker_api::ApiToken;
    use tracker_api::auth::MemoryStore;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::profiles::AuthKind;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        serve: ServeArgs,
    }

    fn parse(args: &[&str]) -> Result<ServeArgs, clap::Error> {
        Wrapper::try_parse_from([&["serve"], args].concat()).map(|w| w.serve)
    }

    #[test]
    fn only_profile_or_http_config() {
        let args = parse(&["--profile", "ci"]).unwrap();
        assert_eq!(args.profile.as_deref(), Some("ci"));
        let args = parse(&["--http-config", "/etc/tracker-mcp/http.toml"]).unwrap();
        assert_eq!(
            args.http_config.as_deref(),
            Some(Path::new("/etc/tracker-mcp/http.toml"))
        );
        let err = parse(&["--http-config", "http.toml", "--profile", "ci"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{err}"
        );
    }

    fn http(text: &str) -> anyhow::Result<HttpSetup> {
        HttpSetup::new(HttpConfig::parse(text, &HTTP_SPEC)?)
    }

    fn http_error(text: &str) -> String {
        format!("{:#}", http(text).err().unwrap())
    }

    #[test]
    fn http_settings_come_from_the_file() {
        let setup = http(
            r#"
listen = "0.0.0.0:9000"
allowed_hosts = ["mcp.example.com"]
allowed_origins = ["http://localhost:6274"]
access = "destructive"
toolsets = ["issues", "gaps"]
cloud_org_id = "bpf-1"
max_request_bytes = 4096
timeout = 5
max_response_bytes = 1000
"#,
        )
        .unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Destructive);
        assert_eq!(
            setup.options.toolsets,
            Some(vec!["issues".to_owned(), "gaps".to_owned()])
        );
        assert!(!setup.options.local_machine);
        assert!(!setup.options.dynamic_toolsets);
        assert_eq!(setup.options.profile, None);
        assert_eq!(setup.listen, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(
            setup.http.allowed_hosts,
            ["localhost", "127.0.0.1", "::1", "mcp.example.com"]
        );
        assert_eq!(setup.http.allowed_origins, ["http://localhost:6274"]);
        assert_eq!(setup.http.org, Some(OrgId::Cloud("bpf-1".into())));
        assert_eq!(setup.http.max_request_bytes, 4096);
        assert_eq!(setup.client.timeout, Duration::from_secs(5));
        assert_eq!(setup.client.max_response_bytes, 1000);
        // У общего клиента нет ни токена, ни организации: они приходят с каждым запросом.
        assert!(setup.client.credentials.is_none());
        assert!(setup.client.org.is_none());
        let (server, _) = setup.server().unwrap();
        assert!(server.instructions().contains("HTTP mode"));
    }

    #[test]
    fn http_defaults() {
        let setup = http("").unwrap();
        assert_eq!(setup.listen, "127.0.0.1:8766".parse().unwrap());
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.options.toolsets, None);
        assert!(setup.options.custom_tools.is_empty());
        assert_eq!(setup.http.org, None);
        assert_eq!(setup.http.allowed_origins, Vec::<String>::new());
        assert_eq!(setup.http.max_request_bytes, 1024 * 1024);
        assert_eq!(setup.client.timeout, Duration::from_secs(60));
        assert_eq!(setup.client.max_response_bytes, 256 * 1024);
    }

    #[test]
    fn http_file_is_checked() {
        let org = http("org_id = \" 12345 \"").unwrap().http.org;
        assert_eq!(org, Some(OrgId::Yandex360("12345".into())));
        let err = http_error("org_id = \"a/b\"");
        assert!(err.starts_with("`org_id`: "), "{err}");
        assert!(!err.contains("a/b"), "{err}");
        let err = http_error("org_id = \"1\"\ncloud_org_id = \"2\"");
        assert!(err.contains("cannot be used together"), "{err}");
        let err = http_error("toolsets = [\"repos\"]");
        assert!(err.contains("unknown toolset `repos`"), "{err}");
        assert!(http_error("max_request_bytes = 0").contains("max_request_bytes"));
        assert!(http_error("timeout = 0").contains("timeout"));
        // Того, что есть только у stdio, в файле нет: профиль, каталоги, наборы по запросу,
        // токены доступа сервера.
        for text in [
            "profile = \"ci\"",
            "allow_path = [\"/tmp\"]",
            "dynamic_toolsets = true",
            "[[tokens]]\nname = \"a\"\nsha256 = \"b\"",
            "listen = \"localhost:80\"",
        ] {
            http_error(text);
        }
    }

    /// Пример для `compose.yaml` и файл образа по умолчанию разбираются, а сам по себе образ
    /// даёт только чтение.
    #[test]
    fn shipped_http_files_are_valid() {
        let example = http(include_str!("../../../../http.example.toml")).unwrap();
        assert_eq!(example.options.max_access, AccessLevel::Read);
        assert!(example.http.allowed_hosts.contains(&"tracker-mcp".into()));

        let image = http(include_str!("../../../../docker/http.toml")).unwrap();
        assert_eq!(image.listen, "0.0.0.0:8766".parse().unwrap());
        assert_eq!(image.options.max_access, AccessLevel::Read);
        assert_eq!(image.http.org, None);
    }

    #[test]
    fn log_filter_is_checked() {
        assert!(log_filter(None).is_ok());
        assert!(log_filter(Some("tracker_mcp_core=debug,info")).is_ok());
        let err = log_filter(Some("tracker=loud")).unwrap_err().to_string();
        assert!(err.contains("`log_level` `tracker=loud`"), "{err}");
    }

    fn settings(write: bool, destructive: bool, toolsets: &[&str]) -> ProfileSettings {
        ProfileSettings {
            allow_write: write,
            allow_destructive: destructive,
            toolsets: toolsets.iter().map(|s| s.to_string()).collect(),
            org: Some(Organization::new(OrgKind::Yandex360, "12345").unwrap()),
            ..ProfileSettings::default()
        }
    }

    /// Профиль `ci` во временном каталоге и токены в памяти: системный keychain не трогаем.
    struct Fixture {
        dir: tempfile::TempDir,
        repo: ProfileRepo,
        store: MemoryStore,
    }

    impl Fixture {
        fn new(token: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = MemoryStore::new();
            if token {
                store.set("ci", &ApiToken::new("serve-test-token")).unwrap();
            }
            Self {
                repo: ProfileRepo::in_dir(dir.path().join("config")),
                dir,
                store,
            }
        }

        fn load_with(
            &self,
            settings: &ProfileSettings,
            approvals: Option<&dyn ApprovalStore>,
        ) -> anyhow::Result<Setup> {
            Setup::load("ci", settings, &self.repo, &self.store, approvals)
        }

        fn load(&self, settings: &ProfileSettings) -> anyhow::Result<Setup> {
            self.load_with(settings, None)
        }

        fn error(&self, settings: &ProfileSettings) -> String {
            format!("{:#}", self.load(settings).err().unwrap())
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.repo.path().with_file_name(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    #[test]
    fn defaults() {
        let setup = Fixture::new(true)
            .load(&settings(false, false, &[]))
            .unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        assert_eq!(setup.options.toolsets, None);
        assert_eq!(setup.options.profile.as_deref(), Some("ci"));
        assert!(setup.options.local_machine);
        assert!(!setup.options.dynamic_toolsets);
        assert!(setup.options.custom_tools.is_empty());
        assert_eq!(setup.client.timeout, Duration::from_secs(60));
        assert_eq!(setup.client.max_response_bytes, 256 * 1024);
        assert_eq!(setup.warning, None);
    }

    #[test]
    fn everything_comes_from_the_profile() {
        let fixture = Fixture::new(true);
        let root = fixture.dir.path().canonicalize().unwrap();
        let saved = ProfileSettings {
            allow_path: vec![root.clone()],
            dynamic_toolsets: true,
            timeout: Some(5),
            max_response_bytes: Some(1000),
            log_level: Some("debug".into()),
            ..settings(true, false, &["boards"])
        };
        let setup = fixture.load(&saved).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert_eq!(setup.options.toolsets, Some(vec!["boards".to_owned()]));
        assert!(setup.options.dynamic_toolsets);
        assert_eq!(setup.client.timeout, Duration::from_secs(5));
        assert_eq!(setup.client.max_response_bytes, 1000);
        // На Windows canonicalize даёт verbatim-путь (`\\?\C:\…`), а в выводе он без префикса.
        let shown = root.display().to_string();
        let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
        let roots = setup.files.describe_roots();
        assert!(roots.contains(shown), "{roots}");

        // В консоли включать наборы по запросу некому: сразу доступны все.
        let setup = fixture.load(&saved.clone().for_console()).unwrap();
        assert!(!setup.options.dynamic_toolsets);
        assert_eq!(
            setup.options.toolsets.unwrap().len(),
            tracker_api::spec::toolsets().len()
        );
        // Без наборов по запросу — наборы профиля.
        let setup = fixture
            .load(&settings(false, false, &["gaps"]).for_console())
            .unwrap();
        assert_eq!(setup.options.toolsets, Some(vec!["gaps".to_owned()]));
        let setup = fixture.load(&settings(false, false, &["all"])).unwrap();
        assert_eq!(
            setup.options.toolsets.unwrap().len(),
            tracker_api::spec::toolsets().len()
        );
    }

    #[test]
    fn profile_access_combinations() {
        let fixture = Fixture::new(true);
        for (write, destructive, level) in [
            (false, false, AccessLevel::Read),
            (true, false, AccessLevel::Write),
            // Профиль, написанный вручную, без allow_write: удаление подразумевает запись.
            (false, true, AccessLevel::Destructive),
            (true, true, AccessLevel::Destructive),
        ] {
            let setup = fixture.load(&settings(write, destructive, &[])).unwrap();
            assert_eq!(
                setup.options.max_access, level,
                "write={write} destructive={destructive}"
            );
        }
    }

    #[test]
    fn unapproved_access_runs_read_only_with_a_warning() {
        let fixture = Fixture::new(true);
        let root = fixture.dir.path().canonicalize().unwrap();
        let saved = ProfileSettings {
            allow_path: vec![root.clone()],
            ..settings(true, true, &[])
        };
        let approvals = MemoryApprovals::default();
        let setup = fixture.load_with(&saved, Some(&approvals)).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);
        let outside = FilePolicy::with_defaults(&[]).unwrap().describe_roots();
        assert_eq!(setup.files.describe_roots(), outside);
        let warning = setup.warning.unwrap();
        assert!(warning.contains("not approved on this Mac"), "{warning}");
        assert!(warning.contains("tracker-mcp ui"), "{warning}");
        // `call` и `ui` ограничены так же.
        let setup = fixture
            .load_with(&saved.clone().for_console(), Some(&approvals))
            .unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Read);

        approvals
            .save(
                "ci",
                &ProfileAccess::new(mcp_kit::AccessLevel::Write, vec![]),
            )
            .unwrap();
        let setup = fixture.load_with(&saved, Some(&approvals)).unwrap();
        assert_eq!(setup.options.max_access, AccessLevel::Write);
        assert!(setup.warning.unwrap().contains("only `write` is approved"));
    }

    /// Файл профилей могли изменить руками, поэтому запуск проверяет настройки сам.
    #[test]
    fn invalid_settings_are_reported() {
        let fixture = Fixture::new(true);
        let err = fixture.error(&settings(false, false, &["repos"]));
        assert!(
            err.starts_with("invalid settings of profile `ci`: unknown toolset `repos`"),
            "{err}"
        );
        let err = fixture.error(&ProfileSettings {
            timeout: Some(0),
            ..settings(false, false, &[])
        });
        assert!(err.contains("`timeout` must be greater than 0"), "{err}");
        let err = fixture.error(&ProfileSettings {
            log_level: Some("tracker=loud".into()),
            ..settings(false, false, &[])
        });
        assert!(err.contains("`log_level` `tracker=loud`"), "{err}");
        let err = fixture.error(&ProfileSettings {
            tools_file: vec!["tools.toml".into()],
            ..settings(false, false, &[])
        });
        assert!(err.contains("must be an absolute path"), "{err}");
        let missing = fixture.dir.path().canonicalize().unwrap().join("missing");
        fixture.error(&ProfileSettings {
            allow_path: vec![missing],
            ..settings(false, false, &[])
        });
    }

    #[test]
    fn setup_requires_token_and_org() {
        let err = Fixture::new(false).error(&settings(false, false, &[]));
        assert!(err.contains("auth login --profile ci"), "{err}");

        let err = Fixture::new(true).error(&ProfileSettings::default());
        assert!(err.contains("--org-id"), "{err}");
        assert!(!err.contains("serve-test-token"));
    }

    const TOOLS_TOML: &str = r#"
[[tools]]
name = "my_open_issues"
description = "Open issues assigned to me"
operation = "search_issues"
jq = ".[] | {key, summary}"

[tools.args]
body = { query = "Assignee: me()" }

[[tools]]
name = "comment_test_1"
description = "Comment on TEST-1"
operation = "issues_add_comment"
args = { issueId = "TEST-1" }
"#;

    fn custom_names(options: &ServerOptions) -> Vec<&str> {
        options
            .custom_tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect()
    }

    #[test]
    fn profile_adds_tools_files_to_the_user_file() {
        let fixture = Fixture::new(true);
        let team = fixture.write("team.toml", TOOLS_TOML);
        let saved = ProfileSettings {
            tools_file: vec![team.clone()],
            ..settings(false, false, &[])
        };
        let setup = fixture.load(&saved).unwrap();
        assert_eq!(
            custom_names(&setup.options),
            ["my_open_issues", "comment_test_1"]
        );
        // Имена проверяются вместе с `tools.toml`.
        fixture.write(tools::TOOLS_FILE, TOOLS_TOML);
        let err = fixture.error(&saved);
        assert!(err.contains("defined more than once"), "{err}");
        std::fs::remove_file(team).unwrap();
        let err = fixture.error(&saved);
        assert!(err.contains("cannot read"), "{err}");
    }

    #[test]
    fn http_reads_only_its_tools_files() {
        let fixture = Fixture::new(false);
        let http_with = |file: &Path| http(&format!("tools_file = [{file:?}]"));
        let team = fixture.write("team.toml", TOOLS_TOML);
        let setup = http_with(&team).unwrap();
        assert_eq!(
            custom_names(&setup.options),
            ["my_open_issues", "comment_test_1"]
        );
        let (server, _) = setup.server().unwrap();
        assert!(server.registry().get("my_open_issues").is_some());
        assert!(server.registry().get("comment_test_1").is_none());

        let bad = fixture.write("bad.toml", "[[tools]]\nname = \"x\"\n");
        let err = http_with(&bad).err().unwrap().to_string();
        assert!(err.contains("bad.toml"), "{err}");
    }

    /// Свой инструмент из `tools.toml` рядом с профилями появляется у агента и вызывает
    /// операцию со своим фильтром.
    #[tokio::test]
    async fn serves_custom_tools_from_config_dir() {
        let api = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/issues/_search"))
            .and(wiremock::matchers::body_json(
                json!({"query": "Assignee: me()"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"key": "TEST-1", "summary": "One", "description": "long"}
            ])))
            .expect(1)
            .mount(&api)
            .await;

        let fixture = Fixture::new(true);
        fixture.write(tools::TOOLS_FILE, TOOLS_TOML);
        let mut setup = fixture.load(&settings(false, false, &[])).unwrap();
        setup.client.base_url = api.uri().parse().unwrap();
        // В тестах текущий бинарник — тестовый, подкоманды `jq-worker` у него нет.
        setup.options.jq = tracker_mcp_core::JqRunner::in_process();
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();
        let tools = client.list_all_tools().await.unwrap();
        assert!(tools.iter().any(|t| t.name == "my_open_issues"));
        assert!(!tools.iter().any(|t| t.name == "comment_test_1"));

        let result = client
            .call_tool(CallToolRequestParams::new("my_open_issues"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let text = result.content[0].as_text().unwrap().text.clone();
        assert_eq!(text, r#"{"key":"TEST-1","summary":"One"}"#);

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }

    /// Сервер из профиля целиком: initialize, tools/list и вызов через in-memory транспорт,
    /// API — wiremock.
    #[tokio::test]
    async fn serves_tools_from_profile() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v3/myself"))
            .and(header("authorization", "OAuth serve-test-token"))
            .and(header("x-org-id", "12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "robot"})))
            .expect(1)
            .mount(&api)
            .await;

        let mut setup = Fixture::new(true)
            .load(&settings(false, false, &[]))
            .unwrap();
        setup.client.base_url = api.uri().parse().unwrap();
        let server = setup.server().unwrap();

        let (server_io, client_io) = tokio::io::duplex(256 * 1024);
        let handle = tokio::spawn(async move {
            let running = server.serve(server_io).await.unwrap();
            let _ = running.waiting().await;
        });
        let client = ().serve(client_io).await.unwrap();

        let info = client.peer_info().unwrap();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("auth login --profile ci"),
            "{instructions}"
        );
        let tools = client.list_all_tools().await.unwrap();
        assert!(
            tools.iter().any(|t| t.name == "get_user_info"),
            "{:?}",
            tools.iter().map(|t| &t.name).collect::<Vec<_>>()
        );
        assert!(
            tools
                .iter()
                .all(|t| t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true))
        );

        let result = client
            .call_tool(CallToolRequestParams::new("get_user_info"))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));

        client.cancel().await.unwrap();
        handle.await.unwrap();
    }

    fn iam_settings(yc_path: Option<PathBuf>) -> ProfileSettings {
        ProfileSettings {
            auth: AuthKind::Iam,
            yc_path,
            org: Some(Organization::new(OrgKind::Cloud, "cloud-org").unwrap()),
            ..ProfileSettings::default()
        }
    }

    #[test]
    fn iam_profile_needs_a_cloud_organization() {
        // Токена в хранилище нет и он не нужен.
        let fixture = Fixture::new(false);
        fixture.load(&iam_settings(None)).unwrap();
        let err = fixture.error(&ProfileSettings {
            org: Some(Organization::new(OrgKind::Yandex360, "1").unwrap()),
            ..iam_settings(None)
        });
        assert!(err.contains("only with a Yandex Cloud"), "{err}");
    }

    /// Профиль с IAM целиком: токен от подменного `yc`, `Authorization: Bearer`, хранилище
    /// не используется.
    #[cfg(unix)]
    #[tokio::test]
    async fn serves_tools_with_iam_tokens_from_yc() {
        let yc_dir = tempfile::tempdir().unwrap();
        let yc = yc_dir.path().join("yc");
        crate::login::testing::write_script(
            &yc,
            "#!/bin/sh\necho '{\"iam_token\": \"serve-iam-token\", \"expires_at\": \"2999-01-01T00:00:00Z\"}'\n",
        );

        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v3/myself"))
            .and(header("authorization", "Bearer serve-iam-token"))
            .and(header("x-cloud-org-id", "cloud-org"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "fed"})))
            .expect(2)
            .mount(&api)
            .await;

        let mut setup = Fixture::new(false).load(&iam_settings(Some(yc))).unwrap();
        assert!(setup.client.credentials.is_none());
        assert!(setup.client.iam.is_some());
        setup.client.base_url = api.uri().parse().unwrap();
        let server = setup.server().unwrap();
        for _ in 0..2 {
            let result = server
                .call("get_user_info", serde_json::Map::new())
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(false), "{result:?}");
        }
    }
}
