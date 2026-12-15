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
        /// Serve TLS with this PEM certificate chain (needs --tls-key).
        #[arg(long, requires = "tls_key")]
        tls_cert: Option<std::path::PathBuf>,
        /// PEM private key for --tls-cert.
        #[arg(long, requires = "tls_cert")]
        tls_key: Option<std::path::PathBuf>,
    },
    /// Send COUNT requests to URL and print how many got each answer.
    Tally {
        url: String,
        /// Connect here instead of resolving the URL's host (the Host header is kept).
        #[arg(long)]
        connect: Option<std::net::SocketAddr>,
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// Requests in flight at once, each on its own connection.
        #[arg(long, default_value_t = 1)]
        concurrency: u32,
        /// Extra header as name=value; repeatable.
        #[arg(long = "header", value_parser = parse_header)]
        headers: Vec<(String, String)>,
        /// PEM CA certificates to trust for an https URL.
        #[arg(long, allow_hyphen_values = true)]
        ca_pem: Option<String>,
    },
    /// Send one GET to URL and print the status and body.
    Get {
        url: String,
        #[arg(long)]
        connect: Option<std::net::SocketAddr>,
    },
    /// Send one GET to URL and print the status and the address the server
    /// saw the request come from (`x-echo-peer`).
    Peer {
        url: String,
        #[arg(long)]
        connect: Option<std::net::SocketAddr>,
        /// Send from this local address.
        #[arg(long)]
        bind: Option<std::net::IpAddr>,
        /// Seconds to wait for the answer.
        #[arg(long, default_value_t = 5)]
        timeout: u64,
    },
    /// Generate a signing key, then print its JSON Web Key Set and a token, one per line.
    MintJwt {
        #[arg(long)]
        issuer: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        audience: String,
        /// Token lifetime in seconds; negative values give an expired token.
        #[arg(long, default_value_t = 3600, allow_hyphen_values = true)]
        ttl: i64,
    },
}

fn parse_header(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| "expected name=value".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    plexus_identity::install_default_provider();
    match Cli::parse().command {
        Command::Serve {
            addr,
            name,
            tls_cert,
            tls_key,
        } => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            let behaviour = plexus_echo::Behaviour::default();
            match (tls_cert, tls_key) {
                (Some(cert), Some(key)) => {
                    let tls = plexus_echo::server_tls(&std::fs::read(cert)?, &std::fs::read(key)?)?;
                    plexus_echo::serve_tls(listener, &name, behaviour, tls);
                }
                _ => {
                    plexus_echo::serve(listener, &name, behaviour);
                }
            }
            std::future::pending::<()>().await;
            Ok(())
        }
        Command::Tally {
            url,
            connect,
            count,
            concurrency,
            headers,
            ca_pem,
        } => {
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let outcomes = plexus_echo::tally_concurrent(
                &url,
                connect,
                count,
                concurrency,
                &headers,
                ca_pem.as_deref(),
            )
            .await?;
            for (outcome, n) in outcomes {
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
        Command::Peer {
            url,
            connect,
            bind,
            timeout,
        } => {
            let (authority, path, addr) = plexus_echo::target(&url, connect).await?;
            let reply = tokio::time::timeout(std::time::Duration::from_secs(timeout), async {
                match bind {
                    Some(bind) => plexus_echo::get_bound(bind, addr, &authority, &path).await,
                    None => plexus_echo::get(addr, &authority, &path, &[]).await,
                }
            })
            .await
            .map_err(|_| anyhow::anyhow!("no answer within {timeout} s"))??;
            let peer = reply
                .headers
                .get("x-echo-peer")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-");
            println!("{} {peer}", reply.status);
            Ok(())
        }
        Command::MintJwt {
            issuer,
            subject,
            audience,
            ttl,
        } => {
            let signer = plexus_echo::jwt::Signer::generate("mint")?;
            println!("{}", signer.jwks());
            println!("{}", signer.token(&issuer, &subject, &audience, ttl)?);
            Ok(())
        }
    }
}
