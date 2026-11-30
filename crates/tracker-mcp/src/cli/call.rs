//! `tracker-mcp call` — вызов инструментов сервера из консоли.
//!
//! Сервер собирается так же, как в `serve` через stdio (настройки профиля, одобрение на
//! macOS), и вызывается MCP-клиентом в этом же процессе ([`mcp_kit::call`]): проверка
//! аргументов, уровни доступа и вырезание учётных данных те же, что у агента. Если в профиле
//! включены наборы по запросу, доступны все наборы.

use std::process::ExitCode;

use anyhow::anyhow;
use clap::Args;
use mcp_kit::approval;
use mcp_kit::call::{self, CallArgs, Session, TerminalIo};
use tracker_api::auth::KeyringStore;

use crate::cli::serve::{Setup, init_logging};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, ProfileRepo};

const CALL_HELP: &str = "\
Without TOOL, lists the tools the profile can use, with their access level. With TOOL and \
--schema, prints the input schema of the tool. Otherwise calls the tool and prints its result; \
the exit code is 1 when the tool returns an error.

Arguments: `name=value` takes the type from the tool's schema (numbers, booleans, JSON arrays \
and objects; a comma-separated list for an array of strings), `name:=JSON` is always JSON, and \
--args takes all arguments as one JSON object (`-` reads it from stdin). Examples:
  tracker-mcp call get_issue issueId=TEST-1 jq='{key, summary}'
  tracker-mcp call api_request method=GET path=/v3/myself

Options (--profile, --args, --schema, --yes, --raw) go before the first tool argument: \
everything after it is passed to the tool.

The settings are those of the profile, as in `serve`; they are changed only with `tracker-mcp \
ui`. On macOS, the access must be approved there. If the profile loads toolsets on demand, every \
toolset is available here. Destructive tools ask for confirmation unless --yes is given.";

#[derive(Debug, Clone, Args)]
#[command(after_help = CALL_HELP)]
pub struct CallCommand {
    /// Profile with the account and the settings of the server.
    #[arg(long, default_value = DEFAULT_PROFILE)]
    pub profile: String,
    #[command(flatten)]
    pub call: CallArgs,
}

pub async fn run(args: CallCommand) -> anyhow::Result<ExitCode> {
    let repo = ProfileRepo::open_default()?;
    let settings = repo.get_or_default(&args.profile)?.for_console();
    init_logging(settings.log_level.as_deref())?;
    let approvals = approval::platform_store(EXE_STEM);
    let setup = Setup::load(
        &args.profile,
        &settings,
        &repo,
        &KeyringStore,
        approvals.as_deref(),
    )?;
    if let Some(warning) = &setup.warning {
        eprintln!("tracker-mcp: {warning}");
    }
    let outcome = call_with(setup, &args.call, &mut TerminalIo::default()).await?;
    Ok(ExitCode::from(outcome.exit_code()))
}

/// Собирает сервер из `setup` и выполняет `call`. Отдельно от [`run`] для тестов.
pub async fn call_with(
    setup: Setup,
    args: &CallArgs,
    io: &mut dyn call::CallIo,
) -> anyhow::Result<call::CallOutcome> {
    let session = Session::start(setup.server()?)
        .await
        .map_err(|err| anyhow!(err))?;
    let outcome = call::run(&session, args, io).await;
    session.close().await;
    outcome.map_err(|err| anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};

    use clap::Parser;
    use serde_json::json;
    use tracker_api::auth::{MemoryStore, TokenStore};
    use tracker_api::{ApiToken, OrgKind, Organization};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::profiles::ProfileSettings;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        call: CallCommand,
    }

    fn parse(args: &[&str]) -> CallCommand {
        let mut argv = vec!["call"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().call
    }

    #[derive(Default)]
    struct BufferIo {
        out: Vec<u8>,
        confirm: bool,
        asked: Vec<String>,
    }

    impl call::CallIo for BufferIo {
        fn out(&mut self) -> &mut dyn Write {
            &mut self.out
        }
        fn read_stdin(&mut self) -> io::Result<String> {
            Ok(String::new())
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_owned());
            Ok(self.confirm)
        }
    }

    /// Профиль во временном каталоге, токен в памяти: системный keychain не трогаем.
    fn load_setup(
        args: &CallCommand,
        settings: ProfileSettings,
        api: &MockServer,
    ) -> (tempfile::TempDir, Setup) {
        let dir = tempfile::tempdir().unwrap();
        let repo = ProfileRepo::in_dir(dir.path().join("config"));
        repo.upsert("ci", settings).unwrap();
        let store = MemoryStore::new();
        store.set("ci", &ApiToken::new("call-test-token")).unwrap();
        let settings = repo.get_or_default(&args.profile).unwrap().for_console();
        let mut setup = Setup::load(&args.profile, &settings, &repo, &store, None).unwrap();
        setup.client.base_url = api.uri().parse().unwrap();
        // В тестах текущий бинарник — тестовый, подкоманды `jq-worker` у него нет.
        setup.options.jq = tracker_mcp_core::JqRunner::in_process();
        (dir, setup)
    }

    fn settings(write: bool, destructive: bool) -> ProfileSettings {
        ProfileSettings {
            allow_write: write,
            allow_destructive: destructive,
            org: Some(Organization::new(OrgKind::Yandex360, "12345").unwrap()),
            // Наборы по запросу в профиле не мешают консоли.
            dynamic_toolsets: true,
            ..ProfileSettings::default()
        }
    }

    #[test]
    fn options_go_before_tool_arguments() {
        assert_eq!(parse(&[]).profile, "default");
        let args = parse(&["--profile", "ci", "get_issue", "issueId=TEST-1", "jq={key}"]);
        assert_eq!(args.profile, "ci");
        assert_eq!(args.call.tool.as_deref(), Some("get_issue"));
        assert_eq!(args.call.params, ["issueId=TEST-1", "jq={key}"]);
        assert!(parse(&["get_issue", "--schema"]).call.schema);
        let args = parse(&["get_issue", "issueId=TEST-1", "--schema"]);
        assert!(!args.call.schema);
        assert_eq!(args.call.params, ["issueId=TEST-1", "--schema"]);
    }

    #[tokio::test]
    async fn lists_and_calls_tools_within_the_profile_access() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v3/myself"))
            .and(header("authorization", "OAuth call-test-token"))
            .and(header("x-org-id", "12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "login": "robot",
                "display": "Robot"
            })))
            .expect(1)
            .mount(&api)
            .await;

        let args = parse(&["--profile", "ci"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        let outcome = call_with(setup, &args.call, &mut io).await.unwrap();
        assert_eq!(outcome.exit_code(), 0);
        let list = String::from_utf8(io.out).unwrap();
        assert!(list.contains("get_issue"), "{list}");
        // Все наборы, но только чтение: инструментов записи и наборов по запросу нет.
        let extra = tracker_api::spec::operations()
            .iter()
            .find(|op| {
                op.access == tracker_api::AccessLevel::Read
                    && !["issues", "queues", "boards", "users"].contains(&op.toolset)
            })
            .unwrap();
        assert!(list.contains(extra.tool_name), "{list}");
        assert!(!list.contains("create_issue"), "{list}");
        assert!(!list.contains("enable_toolset"), "{list}");

        let args = parse(&["--profile", "ci", "get_user_info"]);
        let (_dir, setup) = load_setup(&args, settings(false, false), &api);
        let mut io = BufferIo::default();
        call_with(setup, &args.call, &mut io).await.unwrap();
        let out = String::from_utf8(io.out).unwrap();
        assert!(out.contains("robot"), "{out}");
        assert!(!out.contains("call-test-token"), "{out}");
    }

    #[tokio::test]
    async fn destructive_tools_ask_first() {
        let api = MockServer::start().await;
        let args = parse(&["--profile", "ci", "delete_queue", "queueId=TEST"]);
        let (_dir, setup) = load_setup(&args, settings(true, true), &api);
        let mut io = BufferIo::default();
        let err = call_with(setup, &args.call, &mut io).await.unwrap_err();
        assert!(err.to_string().contains("delete_queue"), "{err}");
        assert_eq!(io.asked.len(), 1);
        assert!(api.received_requests().await.unwrap().is_empty());
    }
}
