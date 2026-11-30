//! agent-session-index 命令行入口。

use clap::{Parser, Subcommand};

use agent_session_index::config::{Config, Paths, Terminal};
use agent_session_index::i18n::{set_lang, tr};
use agent_session_index::launch::gemini::{GeminiExecArgs, gemini_exec_main};
use agent_session_index::service::{self, Launchctl, ServicePaths};
use agent_session_index::upgrade::{self, LATEST_RELEASE_URL, UpgradeOutcome};
use agent_session_index::t;

/// 本机 AI Agent 会话管理服务。不带子命令时等同 `serve`，便于在访达中双击运行。
#[derive(Parser)]
#[command(name = "agent-session-index", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 启动本地网页服务(只监听 127.0.0.1)。
    Serve {
        /// 端口，默认取配置文件中的 port。
        #[arg(long)]
        port: Option<u16>,
        /// 启动后不自动打开浏览器。
        #[arg(long)]
        no_open: bool,
    },
    /// 后台服务：安装后登录时自动运行，不需要终端窗口。
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// 从 GitHub 下载最新版本并替换；装了后台服务时替换服务的程序并自动重启。只有执行这个命令时才联网。
    Upgrade {
        /// 已是最新版本也重新下载安装。
        #[arg(long)]
        force: bool,
    },
    /// 内部使用：复核 Gemini 清理开关后启动 Gemini。
    #[command(hide = true)]
    GeminiExec(GeminiExecArgs),
}

#[derive(Subcommand)]
enum ServiceAction {
    /// 安装(或用当前终端的 PATH 重新安装)并立即启动。
    Install,
    /// 停止并卸载；配置与索引保留。
    Uninstall,
    /// 查看是否已安装、是否在运行。
    Status,
    /// 重启后台服务。
    Restart,
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command.unwrap_or(Command::Serve { port: None, no_open: false }) {
        Command::Serve { port, no_open } => tokio::runtime::Runtime::new()?.block_on(agent_session_index::web::serve(port, !no_open)),
        Command::Service { action } => service_main(action),
        Command::Upgrade { force } => upgrade_main(force),
        Command::GeminiExec(args) => gemini_exec_main(args),
    }
}

/// 读取配置并按其中的语言设置命令行输出语言。
fn load_config() -> anyhow::Result<Config> {
    let config = Config::load(&Paths::resolve().config_file)?;
    set_lang(config.language.resolve());
    Ok(config)
}

/// `upgrade` 子命令：装了后台服务时替换服务使用的程序副本并重启服务，否则替换当前运行的程序。
fn upgrade_main(force: bool) -> anyhow::Result<()> {
    load_config()?;
    let paths = ServicePaths::current();
    let installed = paths.plist.exists();
    // 装了后台服务时以服务使用的程序副本为准：比较它的版本，替换它。
    let (target, current) = if installed {
        let version = service::installed_version(&paths.binary).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        (paths.binary.clone(), version)
    } else {
        (std::env::current_exe()?, env!("CARGO_PKG_VERSION").to_string())
    };
    println!("{}", tr("正在从 GitHub 检查最新版本…", "Checking GitHub for the latest version…"));
    match upgrade::upgrade(LATEST_RELEASE_URL, &current, &target, force)? {
        UpgradeOutcome::UpToDate { version } => println!("{}", t!("已是最新版本 {}。", "Already up to date ({}).", version)),
        UpgradeOutcome::Upgraded { from, to, page } => {
            println!("{}", t!("已从 {} 升级到 {}：{}", "Upgraded from {} to {}: {}", from, to, target.display()));
            println!("{}", t!("发布说明：{}", "Release notes: {}", page));
            if installed {
                Launchctl::system()?.kickstart()?;
                println!("{}", tr("已重启后台服务。", "Background service restarted."));
            } else {
                println!("{}", tr("重新启动服务后生效。", "Restart the service to use the new version."));
            }
        }
    }
    Ok(())
}

/// `service` 子命令：输出语言跟随配置文件中的语言设置。
fn service_main(action: ServiceAction) -> anyhow::Result<()> {
    let config = load_config()?;
    let paths = ServicePaths::current();
    let lc = Launchctl::system()?;
    match action {
        ServiceAction::Install => {
            let path_env = std::env::var("PATH").unwrap_or_default();
            let index_home = std::env::var("AGENT_SESSION_INDEX_HOME").ok();
            service::install(&paths, &std::env::current_exe()?, env!("CARGO_PKG_VERSION"), &path_env, index_home.as_deref(), &lc)?;
            println!("{}", t!("已安装后台服务，登录后会自动运行：http://127.0.0.1:{}/", "Background service installed and starts at login: http://127.0.0.1:{}/", config.port));
            println!("{}", t!("程序：{}", "Program: {}", paths.binary.display()));
            println!("{}", t!("日志：{}", "Log: {}", paths.log.display()));
            if config.terminal == Terminal::Cmux {
                println!(
                    "{}",
                    tr(
                        "默认终端是 cmux：如果恢复会话时提示 cmux 拒绝连接，请在 cmux 设置 > Automation 中把 socket 控制模式改为 password。",
                        "The default terminal is cmux: if resuming a session reports that cmux refused the connection, set the socket control mode to password in cmux Settings > Automation."
                    )
                );
            }
        }
        ServiceAction::Uninstall => {
            service::uninstall(&paths, &lc)?;
            println!("{}", tr("已卸载后台服务，配置与索引都保留。", "Background service uninstalled; settings and index are kept."));
        }
        ServiceAction::Status => {
            let st = service::status(&paths, &lc);
            let state = match (st.installed, st.running) {
                (false, _) => tr("未安装", "not installed"),
                (true, true) => tr("运行中", "running"),
                (true, false) => tr("已安装，未运行", "installed, not running"),
            };
            println!("{}", t!("后台服务：{}", "Background service: {}", state));
            if st.installed {
                let version = service::installed_version(&paths.binary).unwrap_or_else(|| "-".to_string());
                println!("{}", t!("版本：{}", "Version: {}", version));
                println!("{}", t!("程序：{}", "Program: {}", paths.binary.display()));
                println!("{}", t!("日志：{}", "Log: {}", paths.log.display()));
            }
        }
        ServiceAction::Restart => {
            lc.kickstart()?;
            println!("{}", tr("已重启后台服务。", "Background service restarted."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::Cli;

    #[test]
    fn no_subcommand_means_serve() {
        // 在访达中双击运行时不带任何参数，此时应启动服务而不是报错。
        assert!(Cli::try_parse_from(["agent-session-index"]).unwrap().command.is_none());
    }
}
