use std::net::SocketAddr;
use std::path::PathBuf;

use hausteich_server::{start_server, ServerConfig};

const USAGE: &str = "\
Usage: hausteich-server [OPTIONS]

Options:
  --listen <ADDR>      Address to bind (default: 0.0.0.0:8443)
  --data-dir <DIR>     Directory for SQLite and TLS files (default: hausteich-data)
  -h, --help           Show this help
";

struct Cli {
    listen: SocketAddr,
    data_dir: PathBuf,
}

fn parse_args<I>(args: I) -> Result<Option<Cli>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut listen: SocketAddr = "0.0.0.0:8443"
        .parse()
        .expect("default listen address is valid");
    let mut data_dir = PathBuf::from("hausteich-data");
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--listen" => {
                let value = args.next().ok_or("--listen requires an address")?;
                listen = value
                    .parse()
                    .map_err(|_| format!("invalid listen address: {value}"))?;
            }
            "--data-dir" => {
                let value = args.next().ok_or("--data-dir requires a directory")?;
                data_dir = PathBuf::from(value);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some(Cli { listen, data_dir }))
}

#[tokio::main]
async fn main() {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(Some(cli)) => cli,
        Ok(None) => {
            print!("{USAGE}");
            return;
        }
        Err(message) => {
            eprintln!("hausteich-server: {message}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    let config = ServerConfig {
        data_dir: cli.data_dir,
        listen_addr: cli.listen,
    };
    let server = match start_server(config).await {
        Ok(server) => server,
        Err(err) => {
            eprintln!("hausteich-server: could not start: {err}");
            std::process::exit(1);
        }
    };

    println!("Hausteich listening on {}", server.base_url());
    println!(
        "Certificate SHA-256 fingerprint (hex):   {}",
        server.fingerprint()
    );
    println!(
        "Certificate SHA-256 fingerprint (colon): {}",
        server.fingerprint_colon()
    );

    let _ = tokio::signal::ctrl_c().await;
    server.shutdown().await;
}
