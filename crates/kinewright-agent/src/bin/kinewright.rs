//! Local decisions and the private host/attach/MCP-stdio protocol.
#[path = "kinewright/decisions.rs"]
mod decisions;

use kinewright_agent::writer_host::{
    HOST_BODY_BYTES, HostBootstrap, HostClient, HostCommand, HostError, HostLaunch, WriterHost,
};
use std::io::{BufRead as _, Read as _, Write as _};

const HOST_USAGE: &str =
    "Usage: kinewright host|attach|mcp-stdio (private JSON bootstrap on stdin)";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().unwrap_or_else(|| "attach".into());
    if mode == "--help" || mode == "-h" {
        println!("{}\n{HOST_USAGE}", decisions::USAGE);
        return Ok(());
    }
    if mode == "decisions" {
        return decisions::run(args);
    }
    run_host(mode.to_str().unwrap_or_default())?;
    Ok(())
}

fn run_host(mode: &str) -> Result<(), HostError> {
    let mut input = std::io::BufReader::new(std::io::stdin().lock());
    let mut bootstrap = String::new();
    (&mut input)
        .take((HOST_BODY_BYTES + 1) as u64)
        .read_line(&mut bootstrap)?;
    if bootstrap.len() > HOST_BODY_BYTES {
        return Err(HostError::Protocol(
            "private bootstrap exceeds capacity".into(),
        ));
    }
    match mode {
        "host" => {
            // MS2: the writer host admits media through the confined helper
            // shipped beside this executable; without it admission fails.
            if let Err(error) =
                kinewright_project::media_sandbox::configure_media_sandbox_beside_executable()
            {
                eprintln!("media sandbox unavailable: {error}");
            }
            let launch: HostLaunch = serde_json::from_str(&bootstrap)?;
            let host = WriterHost::start_with_issuer(launch.config, launch.auth, launch.issuer)?;
            let mut output = std::io::stdout().lock();
            serde_json::to_writer(&mut output, host.endpoint())?;
            output.write_all(b"\n")?;
            output.flush()?;
            drop(output);
            host.wait();
        }
        "attach" | "mcp-stdio" => {
            let bootstrap: HostBootstrap = serde_json::from_str(&bootstrap)?;
            let client = HostClient::connect(bootstrap.endpoint, bootstrap.auth, bootstrap.roots)?;
            if mode == "mcp-stdio" {
                client.proxy_stdio(input, std::io::stdout().lock())?;
            } else {
                let mut output = std::io::stdout().lock();
                loop {
                    let mut line = String::new();
                    if (&mut input)
                        .take((HOST_BODY_BYTES + 1) as u64)
                        .read_line(&mut line)?
                        == 0
                    {
                        break;
                    }
                    if line.len() > HOST_BODY_BYTES {
                        return Err(HostError::Protocol("command exceeds capacity".into()));
                    }
                    let command: HostCommand = serde_json::from_str(&line)?;
                    let reply = client.request(command)?;
                    serde_json::to_writer(&mut output, &reply)?;
                    output.write_all(b"\n")?;
                    output.flush()?;
                }
            }
        }
        _ => {
            return Err(HostError::Protocol(format!(
                "{}\n{HOST_USAGE}",
                decisions::USAGE
            )));
        }
    }
    Ok(())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
