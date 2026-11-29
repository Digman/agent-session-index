//! agent-session-index 命令行入口。

use clap::{Parser, Subcommand};

use agent_session_index::launch::gemini::{GeminiExecArgs, gemini_exec_main};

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
    /// 内部使用：复核 Gemini 清理开关后启动 Gemini。
    #[command(hide = true)]
    GeminiExec(GeminiExecArgs),
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command.unwrap_or(Command::Serve { port: None, no_open: false }) {
        Command::Serve { port, no_open } => tokio::runtime::Runtime::new()?.block_on(agent_session_index::web::serve(port, !no_open)),
        Command::GeminiExec(args) => gemini_exec_main(args),
    }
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
