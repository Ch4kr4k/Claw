use std::io::{self, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use runtime::{save_user_provider_settings, ConfigLoader, RuntimeProviderConfig};

use crate::ask::{self, Pick};
use crate::DEFAULT_LOCAL_BASE_URL;

/// Esc (or Ctrl+C) at any step: nothing is saved.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("login cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A choice from a list (arrow keys, Enter, Esc cancels the login).
fn choose(
    question: &str,
    options: &[(String, Option<String>)],
    default: usize,
    allow_other: bool,
) -> Result<Pick, Box<dyn std::error::Error>> {
    match ask::pick(question, options, default, allow_other)? {
        Pick::Cancelled => Err(Box::new(Cancelled)),
        pick => Ok(pick),
    }
}

/// A typed answer (Enter accepts, an empty answer keeps the current value,
/// Esc cancels the login).
fn text(prompt: &str, hidden: bool) -> Result<String, Box<dyn std::error::Error>> {
    ask::ask_text(prompt, hidden)?
        .map(|answer| answer.trim().to_string())
        .ok_or_else(|| Box::new(Cancelled) as Box<dyn std::error::Error>)
}

/// How `/login` signs in to the chosen provider.
enum SignIn {
    ApiKey,
    /// The saved `OpenCode` account; no key is stored in the settings.
    OpencodeAccount,
}

/// One provider `/login` can set up.
struct ProviderChoice {
    label: &'static str,
    /// Saved as `provider.kind`; `apply_saved_provider_credentials` turns
    /// it back into the environment variables below.
    kind: &'static str,
    key_env: &'static str,
    url_env: &'static str,
    default_url: &'static str,
    /// Put before a listed model id so it routes to this provider.
    model_prefix: &'static str,
    /// Shown when the model list cannot be fetched.
    suggested_models: &'static [&'static str],
    key_optional: bool,
    note: Option<&'static str>,
}

impl ProviderChoice {
    /// Offers the account sign-in too.
    fn is_opencode(&self) -> bool {
        self.key_env == api::opencode::API_KEY_ENV
    }
}

fn provider_choices() -> Vec<ProviderChoice> {
    let mut choices = vec![
        ProviderChoice {
            label: "Anthropic (Claude API)",
            kind: "anthropic",
            key_env: "ANTHROPIC_API_KEY",
            url_env: "ANTHROPIC_BASE_URL",
            default_url: "https://api.anthropic.com",
            model_prefix: "",
            suggested_models: &["opus", "sonnet", "haiku"],
            key_optional: false,
            note: None,
        },
        ProviderChoice {
            label: "OpenAI",
            kind: "openai",
            key_env: "OPENAI_API_KEY",
            url_env: "OPENAI_BASE_URL",
            default_url: "https://api.openai.com/v1",
            model_prefix: "openai/",
            suggested_models: &["openai/gpt-5.4", "openai/gpt-5.4-mini", "openai/gpt-4.1"],
            key_optional: false,
            note: None,
        },
    ];
    choices.extend(api::all_hosted_providers().map(|hosted| ProviderChoice {
        label: hosted.label,
        kind: hosted.id,
        key_env: hosted.config.api_key_env,
        url_env: hosted.config.base_url_env,
        default_url: hosted.config.default_base_url,
        model_prefix: hosted_model_prefix(hosted.id),
        suggested_models: &[],
        key_optional: false,
        note: hosted.base_url_note,
    }));
    choices.extend([
        ProviderChoice {
            label: "xAI (Grok)",
            kind: "xai",
            key_env: "XAI_API_KEY",
            url_env: "XAI_BASE_URL",
            default_url: "https://api.x.ai/v1",
            model_prefix: "xai/",
            suggested_models: &["xai/grok-3", "xai/grok-3-mini"],
            key_optional: false,
            note: None,
        },
        ProviderChoice {
            label: "Alibaba DashScope (Qwen, Kimi)",
            kind: "dashscope",
            key_env: "DASHSCOPE_API_KEY",
            url_env: "DASHSCOPE_BASE_URL",
            default_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
            model_prefix: "",
            suggested_models: &["qwen/qwen-plus", "qwen/qwen-max", "kimi/kimi-k2.5"],
            key_optional: false,
            note: Some("Model ids are used as qwen/<id> or kimi/<id>."),
        },
        ProviderChoice {
            label: "Local or custom OpenAI-compatible server (llama.cpp, Ollama, vLLM, LM Studio)",
            kind: "local",
            key_env: "CLAW_LOCAL_API_KEY",
            url_env: "CLAW_LOCAL_BASE_URL",
            default_url: DEFAULT_LOCAL_BASE_URL,
            model_prefix: "local/",
            suggested_models: &[],
            key_optional: true,
            note: Some(
                "Ollama: http://127.0.0.1:11434/v1 · LM Studio: http://127.0.0.1:1234/v1 · a remote server needs a key",
            ),
        },
    ]);
    choices
}

/// The model prefix that routes to a hosted provider: its id and a slash
/// (`zai/`, `nvidia/`, or a `customProviders` name). Built once per id.
fn hosted_model_prefix(id: &str) -> &'static str {
    static PREFIXES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let wanted = format!("{id}/");
    let mut prefixes = PREFIXES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(prefix) = prefixes.iter().find(|prefix| **prefix == wanted) {
        return prefix;
    }
    let prefix: &'static str = Box::leak(wanted.into_boxed_str());
    prefixes.push(prefix);
    prefix
}

/// Runs the wizard. Returns the chosen model, `None` when cancelled.
pub fn run_setup_wizard() -> Result<Option<String>, Box<dyn std::error::Error>> {
    if !io::stdin().is_terminal() {
        return Err("setup wizard requires an interactive terminal".into());
    }
    match run_steps() {
        Err(error) if error.is::<Cancelled>() => {
            println!("  Login cancelled; the saved provider and model were not changed.");
            println!();
            Ok(None)
        }
        result => result,
    }
}

fn run_steps() -> Result<Option<String>, Box<dyn std::error::Error>> {
    let (current, active_model) = load_current();
    let choices = provider_choices();
    // The model in use tells which provider is current (`local/qwen…` is the
    // local server), even when an older /login saved another provider; the
    // saved one counts when the model name does not say.
    let current_kind = active_model
        .as_deref()
        .and_then(|model| kind_for_model(model, &choices))
        .or(current.kind())
        .unwrap_or("anthropic")
        .to_string();

    println!();
    println!("  \x1b[1mClaw Code Setup Wizard\x1b[0m");
    println!("  Configure your provider, API key, and model.");
    println!(
        "  ↑↓ and Enter choose, Enter on an empty answer keeps the current value, Esc cancels.\n"
    );

    let choice = prompt_provider(&choices, &current_kind)?;
    // The saved key and URL belong to the saved provider: offering them for
    // another one would send one provider's key to another.
    let same_provider = current.kind() == Some(choice.kind);
    let sign_in = if choice.is_opencode() {
        opencode_sign_in()?
    } else {
        SignIn::ApiKey
    };
    let (api_key, base_url) = match sign_in {
        SignIn::ApiKey => (
            prompt_api_key(choice, &current, same_provider)?,
            prompt_base_url(choice, &current, same_provider)?,
        ),
        // The account's token only goes to the Console's own address.
        SignIn::OpencodeAccount => (String::new(), None),
    };
    let models = fetch_models(choice, &sign_in, &api_key, base_url.as_deref());
    // The model in use counts as current when it belongs to this provider.
    let active_here = active_model
        .as_deref()
        .filter(|model| kind_for_model(model, &choices) == Some(choice.kind));
    let model = prompt_model(choice, &current, same_provider, active_here, &models)?;
    let fast_model = prompt_fast_model(model.as_deref(), &models)?;

    save_user_provider_settings(choice.kind, &api_key, base_url.as_deref(), model.as_deref())?;

    match fast_model {
        FastModel::Keep => {}
        FastModel::SameAsMain => remove_settings_field("subagentModel")?,
        FastModel::Model(fast) => save_settings_field("subagentModel", &fast)?,
    }

    forget_replaced_credentials(choice, &current);
    crate::apply_saved_provider_credentials();

    println!();
    println!("  \x1b[32mProvider saved to ~/.claw/settings.json\x1b[0m");
    if matches!(sign_in, SignIn::OpencodeAccount) && env_is_set(choice.key_env) {
        println!(
            "  \x1b[33m{0} is set in your environment and is used instead of the account; unset {0} to use the account.\x1b[0m",
            choice.key_env
        );
    }
    println!();

    Ok(model)
}

fn env_is_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.trim().is_empty())
}

/// Startup put the saved key and URL in the environment. Takes out those of
/// the provider just set up, so the new ones apply at once; variables the
/// user set to something else stay and win, as at startup.
fn forget_replaced_credentials(choice: &ProviderChoice, previous: &RuntimeProviderConfig) {
    let (Some(kind), Some(key)) = (previous.kind(), previous.api_key()) else {
        return;
    };
    for (name, value) in crate::saved_provider_env(kind, key, previous.base_url()) {
        if [choice.key_env, choice.url_env].contains(&name)
            && std::env::var(name).is_ok_and(|current| current == value)
        {
            std::env::remove_var(name);
        }
    }
}

/// Asks how to sign in to `OpenCode`, and signs in to the account if chosen.
fn opencode_sign_in() -> Result<SignIn, Box<dyn std::error::Error>> {
    let account = (
        "OpenCode Console account".to_string(),
        Some("sign in with your browser".to_string()),
    );
    let key = (
        "API key".to_string(),
        Some(format!(
            "created under Keys in the Console; {}",
            api::opencode::API_KEY_ENV
        )),
    );
    let question = "How do you want to sign in to OpenCode?";
    let picked = match api::opencode::saved_session() {
        Some(session) => {
            let stay = (
                format!("Continue as {}", session.label()),
                Some("already signed in".to_string()),
            );
            let another = ("Sign in again or switch account".to_string(), account.1);
            match choose(question, &[stay, another, key], 0, false)? {
                Pick::Index(0) => return Ok(SignIn::OpencodeAccount),
                Pick::Index(index) => index - 1,
                _ => return Err(Box::new(Cancelled)),
            }
        }
        None => match choose(question, &[account, key], 0, false)? {
            Pick::Index(index) => index,
            _ => return Err(Box::new(Cancelled)),
        },
    };
    if picked == 1 {
        return Ok(SignIn::ApiKey);
    }
    let session = opencode_device_login()?;
    api::opencode::save_session(&session)?;
    println!("  \x1b[32m✓ Signed in as {}\x1b[0m", session.label());
    Ok(SignIn::OpencodeAccount)
}

/// Opens the sign-in page and waits until it is approved there.
fn opencode_device_login() -> Result<api::opencode::Session, Box<dyn std::error::Error>> {
    print!("  Contacting OpenCode …");
    let _ = io::stdout().flush();
    let login = match block_on(api::opencode::start_device_login()) {
        Ok(login) => login,
        Err(error) => {
            println!();
            return Err(format!("could not start the OpenCode sign-in: {error}").into());
        }
    };
    println!("\r\x1b[2K  Approve the sign-in in your browser:");
    println!();
    println!("    \x1b[4m{}\x1b[0m", login.url);
    println!("    Code: \x1b[1m{}\x1b[0m", login.user_code);
    println!();
    let reopen = if open_in_browser(&login.url) {
        "Enter opens the page again · "
    } else {
        println!("  No browser could be opened here; open the link on any device.");
        ""
    };

    let deadline = Instant::now() + login.expires_in;
    // Dropped on return, which stops the polling.
    let (_waiting, stop) = mpsc::channel();
    let polls = poll_in_background(login.clone(), stop);
    let mut frame = 0_usize;
    let outcome = ask::wait_for(
        || {
            frame += 1;
            let left = deadline.saturating_duration_since(Instant::now()).as_secs();
            let spinner = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][frame % 10];
            format!(
                "{spinner} Waiting for approval ({}:{:02} left) · {reopen}Esc cancels",
                left / 60,
                left % 60
            )
        },
        || match polls.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => None,
            Err(mpsc::TryRecvError::Empty) => Some(Err("the code expired".to_string())),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("polling stopped".to_string())),
        },
        || {
            open_in_browser(&login.url);
        },
    )?;
    match outcome {
        Some(Ok(session)) => Ok(*session),
        Some(Err(error)) => {
            Err(format!("OpenCode sign-in failed: {error}. Run /login to try again.").into())
        }
        None => Err(Box::new(Cancelled)),
    }
}

type PollResult = Result<Box<api::opencode::Session>, String>;

/// Polls the Console until the sign-in is approved, refused or expired.
/// Stops when the other end of `stop` is dropped (the user cancelled).
fn poll_in_background(
    login: api::opencode::DeviceLogin,
    stop: mpsc::Receiver<()>,
) -> mpsc::Receiver<PollResult> {
    use api::opencode::DevicePoll;
    let (send, receive) = mpsc::sync_channel::<PollResult>(1);
    std::thread::spawn(move || {
        let deadline = Instant::now() + login.expires_in;
        let mut interval = login.interval;
        while Instant::now() < deadline {
            if stop.recv_timeout(interval) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            match block_on(api::opencode::poll_device_login(&login)) {
                // A passing network problem: keep asking.
                Ok(DevicePoll::Pending) | Err(_) => {}
                Ok(DevicePoll::SlowDown) => interval += Duration::from_secs(5),
                Ok(DevicePoll::Approved(session)) => {
                    let _ = send.send(Ok(session));
                    return;
                }
                Ok(DevicePoll::Failed(reason)) => {
                    let _ = send.send(Err(reason));
                    return;
                }
            }
        }
    });
    receive
}

/// Opens a web page without touching the terminal. `false` when there is no
/// desktop to open it on.
fn open_in_browser(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = {
        // Without a display xdg-open may start a text browser in this terminal.
        if !env_is_set("DISPLAY") && !env_is_set("WAYLAND_DISPLAY") {
            return false;
        }
        Command::new("xdg-open")
    };
    let child = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    std::thread::spawn(move || child.wait());
    true
}

/// `/logout`: forgets the saved provider and key, the `OpenCode` account, or
/// both. Asks which when both are there.
pub fn run_logout() -> Result<(), Box<dyn std::error::Error>> {
    let (saved, _) = load_current();
    // An account sign-in saves its provider without a key.
    let other_provider = saved.kind().is_some_and(|kind| {
        !kind.starts_with("opencode") || saved.api_key().is_some_and(|key| !key.is_empty())
    });
    let (mut settings, mut account) = (true, false);
    if let Some(session) = api::opencode::saved_session() {
        account = true;
        if other_provider && io::stdin().is_terminal() {
            let options = [
                (format!("OpenCode account {}", session.label()), None),
                (
                    format!(
                        "Saved {} provider, key and model",
                        saved.kind().unwrap_or("provider")
                    ),
                    None,
                ),
                ("Both".to_string(), None),
            ];
            match choose("What do you want to sign out of?", &options, 0, false) {
                Ok(Pick::Index(0)) => settings = false,
                Ok(Pick::Index(1)) => account = false,
                Ok(Pick::Index(_)) => {}
                _ => {
                    println!("  Nothing was changed.");
                    return Ok(());
                }
            }
        }
    }
    if account && api::opencode::sign_out()? {
        println!("Signed out of the OpenCode account on this machine.");
    }
    if settings && (saved.kind().is_some() || !account) {
        runtime::clear_user_provider_settings()?;
        println!("Removed the saved provider, key and model from ~/.claw/settings.json.");
    }
    println!("Keys in environment variables (ANTHROPIC_API_KEY, OPENAI_API_KEY, …) still apply; unset them to sign out completely. /login sets a provider again.");
    Ok(())
}

/// Runs a request to its end from synchronous code, inside or outside a
/// Tokio runtime.
fn block_on<T: Send>(
    future: impl std::future::Future<Output = Result<T, String>> + Send,
) -> Result<T, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| error.to_string())?
                    .block_on(future)
            })
            .join()
            .unwrap_or_else(|_| Err("the request failed".to_string()))
    })
}

/// The saved provider settings and the model in use (aliases resolved).
fn load_current() -> (RuntimeProviderConfig, Option<String>) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let Ok(config) = ConfigLoader::default_for(&cwd).load() else {
        return (RuntimeProviderConfig::default(), None);
    };
    let model = config
        .model()
        .filter(|model| !model.trim().is_empty())
        .map(crate::resolve_model_alias_with_config);
    (config.provider().clone(), model)
}

/// The provider a model name routes to, among the `/login` choices.
fn kind_for_model(model: &str, choices: &[ProviderChoice]) -> Option<&'static str> {
    let model = model.trim().to_ascii_lowercase();
    if model.starts_with("qwen/") || model.starts_with("kimi/") {
        return Some("dashscope");
    }
    if let Some(choice) = choices
        .iter()
        .find(|choice| !choice.model_prefix.is_empty() && model.starts_with(choice.model_prefix))
    {
        return Some(choice.kind);
    }
    if model.starts_with("gpt-") {
        return Some("openai");
    }
    (model.starts_with("claude") || model.starts_with("anthropic/")).then_some("anthropic")
}

fn prompt_provider<'a>(
    choices: &'a [ProviderChoice],
    current_kind: &str,
) -> Result<&'a ProviderChoice, Box<dyn std::error::Error>> {
    let options: Vec<(String, Option<String>)> = choices
        .iter()
        .map(|choice| {
            let mut note = choice.key_env.to_string();
            if choice.is_opencode() {
                note.insert_str(0, "browser sign-in or ");
            }
            if choice.kind == current_kind {
                note.insert_str(0, "current · ");
            }
            (choice.label.to_string(), Some(note))
        })
        .collect();
    let default = choices
        .iter()
        .position(|choice| choice.kind == current_kind)
        .unwrap_or(0);
    // With the models.dev providers the list is long: type to filter it.
    match ask::pick_filtered("Provider (type to filter)", &options, default)? {
        Pick::Index(index) => Ok(&choices[index]),
        _ => Err(Box::new(Cancelled)),
    }
}

fn prompt_api_key(
    choice: &ProviderChoice,
    current: &RuntimeProviderConfig,
    same_provider: bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let env_var = choice.key_env;
    let current_key = if same_provider {
        current.api_key().filter(|key| !key.is_empty())
    } else {
        None
    };
    let hint = match current_key {
        Some(key) => format!("[{}]", mask_key(key)),
        None if choice.key_optional => "(optional)".to_string(),
        None => "(none)".to_string(),
    };

    let env_set = std::env::var(env_var).ok().is_some_and(|v| !v.is_empty());
    if env_set {
        println!("  {env_var} is set in environment (will take priority over stored key)");
    }

    let input = text(&format!("API key ({env_var}) {hint}:"), true)?;
    let key = if input.is_empty() {
        current_key.unwrap_or("").to_string()
    } else {
        input
    };

    if key.is_empty() && !env_set && !choice.key_optional {
        eprintln!(
            "  \x1b[33mWarning: no API key configured. Set {env_var} or re-run /login.\x1b[0m"
        );
    }

    Ok(key)
}

fn mask_key(key: &str) -> String {
    let chars = key.chars().collect::<Vec<_>>();
    if chars.len() > 4 {
        format!(
            "****{}",
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    } else {
        "****".to_string()
    }
}

fn prompt_base_url(
    choice: &ProviderChoice,
    current: &RuntimeProviderConfig,
    same_provider: bool,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let default_url = choice.default_url;
    let current_url = same_provider
        .then(|| current.base_url())
        .flatten()
        .filter(|url| !url.is_empty())
        .unwrap_or(default_url);

    let env_var = choice.url_env;
    if std::env::var(env_var).ok().is_some_and(|v| !v.is_empty()) {
        println!("  {env_var} is set in environment (will take priority over stored URL)");
    }
    if let Some(note) = choice.note {
        println!("    {note}");
    }

    let input = text(&format!("Base URL [{current_url}]:"), false)?;
    let url = if input.is_empty() {
        current_url.to_string()
    } else {
        input
    };
    // The local server's URL is always saved; for the others the default
    // is implied.
    if url.trim_end_matches('/') == default_url && choice.kind != "local" {
        Ok(None)
    } else {
        Ok(Some(url))
    }
}

/// The provider's model ids, from its `/models` endpoint, with the prefix
/// that routes them here. Empty when the list cannot be fetched.
fn fetch_models(
    choice: &ProviderChoice,
    sign_in: &SignIn,
    api_key: &str,
    base_url: Option<&str>,
) -> Vec<String> {
    let account = matches!(sign_in, SignIn::OpencodeAccount);
    let key = if api_key.is_empty() {
        std::env::var(choice.key_env).unwrap_or_default()
    } else {
        api_key.to_string()
    };
    if key.is_empty() && !choice.key_optional && !account {
        return Vec::new();
    }
    if choice.is_opencode() && base_url.is_none() {
        print!("  Fetching your workspace's models …");
        let _ = io::stdout().flush();
        let key = (!account).then_some(key.as_str());
        let models = block_on(api::opencode::workspace_models(key));
        let ids = models.map(|models| models.into_iter().map(|model| model.id).collect());
        return report_models(choice, ids);
    }
    let url = base_url.unwrap_or(choice.default_url).to_string();
    print!("  Fetching models from {url} …");
    let _ = io::stdout().flush();
    let result = block_on(api::list_models(&url, &key, choice.kind == "anthropic"));
    report_models(choice, result)
}

fn report_models(choice: &ProviderChoice, result: Result<Vec<String>, String>) -> Vec<String> {
    match result {
        Ok(ids) => {
            println!(" {} found", ids.len());
            if ids.is_empty() && choice.is_opencode() {
                println!(
                    "  Your workspace offers no {} models claw can use.",
                    choice.label
                );
            }
            ids.into_iter()
                .map(|id| model_name_for(choice, &id))
                .collect()
        }
        Err(error) => {
            println!(" \x1b[33mfailed\x1b[0m ({error})");
            Vec::new()
        }
    }
}

/// The label of `OpenCode`'s models that its Go subscription includes.
pub(crate) const OPENCODE_GO: &str = "OpenCode · Go plan";

/// The models of every provider claw can reach now, for the `/model`
/// picker: each provider whose key is set (all of `/login`'s list), `OpenCode`
/// with a signed-in account, and the local server when it answers. Fetched in
/// parallel; a provider whose list cannot be fetched is left out. Pairs of
/// (provider label, model names routed to it).
pub fn available_models() -> Vec<(&'static str, Vec<String>)> {
    let signed_in = api::opencode::saved_session().is_some();
    let jobs = provider_choices()
        .into_iter()
        .filter_map(|choice| {
            let key = std::env::var(choice.key_env).unwrap_or_default();
            let account = key.trim().is_empty() && choice.is_opencode() && signed_in;
            if key.trim().is_empty() && !choice.key_optional && !account {
                return None;
            }
            let url = std::env::var(choice.url_env)
                .ok()
                .filter(|url| !url.trim().is_empty())
                .unwrap_or_else(|| choice.default_url.to_string());
            Some(std::thread::spawn(move || {
                let name = |id: &String| model_name_for(&choice, id);
                if choice.is_opencode() && url == choice.default_url {
                    let key = (!account).then_some(key.as_str());
                    let models = block_on(api::opencode::workspace_models(key)).ok()?;
                    let (go, balance): (Vec<_>, Vec<_>) =
                        models.into_iter().partition(|model| model.go);
                    let names = |models: Vec<api::opencode::WorkspaceModel>| {
                        models.iter().map(|model| name(&model.id)).collect()
                    };
                    return Some(vec![
                        (OPENCODE_GO, names(go)),
                        (choice.label, names(balance)),
                    ]);
                }
                let ids = block_on(api::list_models(&url, &key, choice.kind == "anthropic"));
                let label = if choice.kind == "local" {
                    "local server"
                } else {
                    choice.label
                };
                Some(vec![(label, ids.ok()?.iter().map(name).collect())])
            }))
        })
        .collect::<Vec<_>>();
    jobs.into_iter()
        .filter_map(|job| job.join().ok().flatten())
        .flatten()
        .filter(|(_, names): &(_, Vec<String>)| !names.is_empty())
        .collect()
}

fn model_name_for(choice: &ProviderChoice, id: &str) -> String {
    match choice.kind {
        // DashScope routes by model family.
        "dashscope" if id.starts_with("kimi") => format!("kimi/{id}"),
        "dashscope" => format!("qwen/{id}"),
        _ => format!("{}{id}", choice.model_prefix),
    }
}

/// Longer lists are filtered by typing; OpenRouter alone offers hundreds.
const FILTER_LISTS_OVER: usize = 9;

/// A model from `options`, or a typed name that is not listed.
fn choose_model(
    question: &str,
    options: &[(String, Option<String>)],
    default: usize,
) -> Result<Pick, Box<dyn std::error::Error>> {
    if options.len() <= FILTER_LISTS_OVER {
        return choose(question, options, default, true);
    }
    let question = format!("{question} · type to filter, or a full name that is not listed");
    match ask::pick_filtered(&question, options, default)? {
        Pick::Cancelled => Err(Box::new(Cancelled)),
        pick => Ok(pick),
    }
}

fn prompt_model(
    choice: &ProviderChoice,
    current: &RuntimeProviderConfig,
    same_provider: bool,
    active_model: Option<&str>,
    models: &[String],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let current_model = same_provider
        .then(|| current.model())
        .flatten()
        .filter(|model| !model.is_empty())
        .or(active_model)
        .map(str::to_string);
    let mut listed: Vec<String> = if models.is_empty() {
        choice
            .suggested_models
            .iter()
            .map(|model| prefixed_model(choice, model))
            .collect()
    } else {
        models.to_vec()
    };
    if let Some(current) = &current_model {
        if !listed.contains(current) {
            listed.insert(0, current.clone());
        }
    }
    if listed.is_empty() {
        let typed = text("Model name:", false)?;
        return Ok((!typed.is_empty()).then(|| prefixed_model(choice, &typed)));
    }
    let options: Vec<(String, Option<String>)> = listed
        .iter()
        .map(|model| {
            let note = (current_model.as_ref() == Some(model)).then(|| "current".to_string());
            (model.clone(), note)
        })
        .collect();
    let default = current_model
        .as_ref()
        .and_then(|current| listed.iter().position(|model| model == current))
        .unwrap_or(0);
    match choose_model("Model", &options, default)? {
        Pick::Index(index) => Ok(Some(listed[index].clone())),
        Pick::Typed(name) => Ok(Some(prefixed_model(choice, &name))),
        Pick::Cancelled => Err(Box::new(Cancelled)),
    }
}

/// Adds the provider's prefix to a typed model name that lacks it, so it is
/// routed to the provider just configured.
fn prefixed_model(choice: &ProviderChoice, model: &str) -> String {
    let prefix = choice.model_prefix;
    // Aliases (opus, sonnet) and names already routed elsewhere stay as typed.
    if prefix.is_empty() || model.starts_with(prefix) {
        return model.to_string();
    }
    if choice.kind == "openai" && model.starts_with("gpt-") {
        return model.to_string();
    }
    format!("{prefix}{model}")
}

/// What to do with `subagentModel`.
enum FastModel {
    Keep,
    SameAsMain,
    Model(String),
}

fn prompt_fast_model(
    main_model: Option<&str>,
    models: &[String],
) -> Result<FastModel, Box<dyn std::error::Error>> {
    println!();
    println!("  A smaller, cheaper model can run the Agent tool's Explore, Plan and");
    println!("  Verification sub-agents to save tokens.");
    let current_fast = load_current_settings_field("subagentModel");
    let mut options: Vec<(String, Option<String>)> = Vec::new();
    if let Some(fast) = &current_fast {
        options.push((fast.clone(), Some("current; keep it".to_string())));
    }
    options.push((
        SAME_AS_MAIN.to_string(),
        main_model.map(|model| format!("sub-agents use {model}")),
    ));
    for model in models {
        if Some(model) != current_fast.as_ref() {
            options.push((model.clone(), None));
        }
    }
    match choose_model("Fast model for sub-agents", &options, 0)? {
        Pick::Index(index) => {
            let label = &options[index].0;
            Ok(if label == SAME_AS_MAIN {
                FastModel::SameAsMain
            } else if Some(label) == current_fast.as_ref() {
                FastModel::Keep
            } else {
                FastModel::Model(label.clone())
            })
        }
        Pick::Typed(name) => Ok(FastModel::Model(name)),
        Pick::Cancelled => Err(Box::new(Cancelled)),
    }
}

const SAME_AS_MAIN: &str = "Same as the main model";

fn load_current_settings_field(field: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let settings_path = std::path::Path::new(&home).join(".claw/settings.json");
    let content = std::fs::read_to_string(&settings_path).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    json.get(field)?.as_str().map(ToString::to_string)
}

pub(crate) fn save_settings_field(
    field: &str,
    value: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    save_settings_value(field, serde_json::Value::String(value.to_string()))
}

/// Sets `field` in `~/.claw/settings.json` to any JSON `value`.
pub(crate) fn save_settings_value(
    field: &str,
    value: serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::var("HOME")?;
    let settings_dir = std::path::Path::new(&home).join(".claw");
    let settings_path = settings_dir.join("settings.json");

    let mut settings: serde_json::Value = if settings_path.exists() {
        let content = std::fs::read_to_string(&settings_path)?;
        serde_json::from_str(&content)?
    } else {
        serde_json::json!({})
    };

    if let Some(obj) = settings.as_object_mut() {
        obj.insert(field.to_string(), value);
    }

    std::fs::create_dir_all(&settings_dir)?;
    std::fs::write(&settings_path, serde_json::to_string_pretty(&settings)?)?;
    Ok(())
}

fn remove_settings_field(field: &str) -> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::var("HOME")?;
    let settings_path = std::path::Path::new(&home).join(".claw/settings.json");
    let Ok(content) = std::fs::read_to_string(&settings_path) else {
        return Ok(());
    };
    let mut settings: serde_json::Value = serde_json::from_str(&content)?;
    if let Some(obj) = settings.as_object_mut() {
        if obj.remove(field).is_some() {
            std::fs::write(&settings_path, serde_json::to_string_pretty(&settings)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{model_name_for, prefixed_model, provider_choices};

    fn choice(kind: &str) -> super::ProviderChoice {
        provider_choices()
            .into_iter()
            .find(|choice| choice.kind == kind)
            .expect("provider listed")
    }

    #[test]
    fn lists_every_supported_provider_once() {
        let kinds = provider_choices()
            .iter()
            .map(|choice| choice.kind)
            .collect::<Vec<_>>();
        for kind in [
            "anthropic",
            "openai",
            "opencode",
            "zai",
            "openrouter",
            "deepseek",
            "gemini",
            "groq",
            "mistral",
            "xai",
            "dashscope",
            "local",
        ] {
            assert_eq!(kinds.iter().filter(|k| **k == kind).count(), 1, "{kind}");
        }
    }

    #[test]
    fn listed_and_typed_models_route_to_the_chosen_provider() {
        assert_eq!(model_name_for(&choice("zai"), "glm-4.6"), "zai/glm-4.6");
        assert_eq!(
            model_name_for(&choice("openrouter"), "anthropic/claude-sonnet-4"),
            "openrouter/anthropic/claude-sonnet-4"
        );
        assert_eq!(
            model_name_for(&choice("dashscope"), "kimi-k2.5"),
            "kimi/kimi-k2.5"
        );
        assert_eq!(
            model_name_for(&choice("dashscope"), "qwen-max"),
            "qwen/qwen-max"
        );
        assert_eq!(model_name_for(&choice("local"), "qwen3"), "local/qwen3");
        assert_eq!(prefixed_model(&choice("zai"), "glm-4.6"), "zai/glm-4.6");
        assert_eq!(prefixed_model(&choice("zai"), "zai/glm-4.6"), "zai/glm-4.6");
        assert_eq!(prefixed_model(&choice("anthropic"), "opus"), "opus");
        assert_eq!(prefixed_model(&choice("openai"), "gpt-5.4"), "gpt-5.4");
        assert_eq!(prefixed_model(&choice("openai"), "o3"), "openai/o3");
    }

    #[test]
    fn only_opencode_offers_the_account_sign_in() {
        let kinds = provider_choices()
            .iter()
            .filter(|choice| choice.is_opencode())
            .map(|choice| choice.kind)
            .collect::<Vec<_>>();
        assert_eq!(kinds, ["opencode"]);
        assert_eq!(
            model_name_for(&choice("opencode"), "kimi-k3"),
            "opencode/kimi-k3"
        );
    }

    #[test]
    fn the_model_in_use_tells_the_current_provider() {
        let choices = provider_choices();
        let kind = |model| super::kind_for_model(model, &choices);
        assert_eq!(kind("local/qwen36-35b-a3b"), Some("local"));
        assert_eq!(kind("zai/glm-4.6"), Some("zai"));
        assert_eq!(
            kind("nvidia/qwen/qwen3-coder-480b-a35b-instruct"),
            Some("nvidia")
        );
        assert_eq!(kind("qwen/qwen-plus"), Some("dashscope"));
        assert_eq!(kind("gpt-5.4"), Some("openai"));
        assert_eq!(kind("anthropic/claude-opus-4-7"), Some("anthropic"));
        assert_eq!(kind("something-else"), None);
    }
}
