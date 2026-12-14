use anyhow::Result;
use clap::{Parser, Subcommand};

/// Test-only echo server and client.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Answer every request with NAME.
    Serve {
        #[arg(long, default_value = "0.0.0.0:8080")]
        addr: std::net::SocketAddr,
        #[arg(long, env = "ECHO_NAME", default_value = "echo")]
        name: String,
    },
    /// Send COUNT requests to URL and print how many got each answer.
    Tally {
        url: String,
        /// Connect here instead of resolving the URL's host (the Host header is kept).
        #[arg(long)]
        connect: Option<std::net::SocketAddr>,
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// Extra header as name=value; repeatable.
        #[arg(long = "header", value_parser = parse_header)]
        headers: Vec<(String, String)>,
    },
    /// Send one GET to URL and print the status and body.
    Get {
        url: String,
        #[arg(long)]
        connect: Option<std::net::SocketAddr>,
    },
}

fn parse_header(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| "expected name=value".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Serve { addr, name } => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            plexus_echo::serve(listener, &name, plexus_echo::Behaviour::default());
            std::future::pending::<()>().await;
            Ok(())
        }
        Command::Tally {
            url,
            connect,
            count,
            headers,
        } => {
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            for (outcome, n) in plexus_echo::tally(&url, connect, count, &headers).await? {
                println!("{n} {outcome}");
            }
            Ok(())
        }
        Command::Get { url, connect } => {
            let (authority, path, addr) = plexus_echo::target(&url, connect).await?;
            let reply = plexus_echo::get(addr, &authority, &path, &[]).await?;
            println!("{}", reply.status);
            print!("{}", reply.body);
            Ok(())
        }
    }
}
