//! vpn-cli 可执行入口。
//!
//! 解析命令行并分发到 [`vpn_cli::cli`] 中的执行函数。需要网络 / IPC / 设备 /
//! 钥匙串的路径在运行期生效；无凭证或 daemon 未运行时给出可读提示。

use vpn_cli::cli::{self, Command, DaemonAction};
use vpn_cli::config::CredentialRepo;
use vpn_cli::error::CliResult;
use vpn_cli::{daemon, ipc};

#[tokio::main]
async fn main() {
    init_tracing();
    if let Err(e) = run().await {
        eprintln!("vpn-cli: {e}");
        std::process::exit(1);
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

async fn run() -> CliResult<()> {
    let cli = cli::parse();
    // 凭证后端：优先 keyring，失败降级加密文件。
    let repo = credential_repo();

    match &cli.command {
        Command::Login {
            server,
            username,
            password,
        } => {
            let msg =
                cli::run_login(server, username.as_deref(), password.as_deref(), &repo).await?;
            println!("{msg}");
        }
        Command::Logout => {
            let msg = cli::run_logout(&repo).await?;
            println!("{msg}");
        }
        Command::Up | Command::Down | Command::Status => {
            let socket = ipc::default_socket_path();
            let msg = cli::run_ipc_command(&cli.command, &socket).await?;
            println!("{msg}");
        }
        Command::Daemon { action } => match action {
            #[cfg(target_os = "linux")]
            DaemonAction::Drain => {
                vpn_cli::update::drain()
                    .await
                    .map_err(|e| vpn_cli::error::CliError::Other(format!("{e:#}")))?;
            }
            DaemonAction::Run => {
                let mut config = cli::build_daemon_config(&repo)?;
                config.control_store = Some(vpn_cli::config::ControlStoreHandle(
                    std::sync::Arc::new(credential_repo()),
                ));
                tracing::info!(server = %config.server_url, "daemon 启动");
                daemon::run(config).await?;
            }
            other => {
                let msg = cli::run_daemon_admin(other)?;
                println!("{msg}");
            }
        },
        Command::Update { action } => {
            #[cfg(target_os = "linux")]
            vpn_cli::update::dispatch(action)
                .await
                .map_err(|e| vpn_cli::error::CliError::Other(format!("{e:#}")))?;
            #[cfg(not(target_os = "linux"))]
            {
                let _ = action;
                return Err(vpn_cli::error::CliError::Invalid(
                    "自动升级仅支持 Linux systemd 系统服务".into(),
                ));
            }
        }
    }
    Ok(())
}

/// 选择凭证后端：系统钥匙串（keyring）为主路径。
///
/// 真机降级：当 keyring 不可用（如 Linux headless / 容器内无 libsecret）时，
/// 设环境变量 `VPN_CLI_CRED_BACKEND=file` 改用加密文件存储
/// （`~/.config/vpn-cli/creds.enc`）。默认仍走 keyring。
fn credential_repo() -> CredentialRepo {
    let use_file = std::env::var("VPN_CLI_CRED_BACKEND")
        .map(|v| v.eq_ignore_ascii_case("file"))
        .unwrap_or(false);
    if use_file {
        match CredentialRepo::file() {
            Ok(repo) => return repo,
            Err(e) => eprintln!("vpn-cli: 文件凭证后端不可用，回退 keyring: {e}"),
        }
    }
    CredentialRepo::keyring()
}
