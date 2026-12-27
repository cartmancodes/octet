//! `octet-relay`: serves the relay on `PORT` (8080 unset), on the address `OCTET_RELAY_HOST` names
//! (every interface unset), until `SIGTERM` or Ctrl-C. `OCTET_RELAY_CLIENT_ADDRESS_HEADER` names
//! the header the proxy in front writes the client's address to. `octet-relay probe <url>` checks
//! a running relay end to end, and exits 0, or prints why it failed and exits 1.
#![forbid(unsafe_code)]
use octet_relay::{Config, probe, serve};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use std::{
    env::{self, VarError},
    net::{IpAddr, Ipv4Addr},
    process::ExitCode,
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};

/// The port served when `PORT` is unset.
const DEFAULT_PORT: u16 = 8080;
/// The address listened on when `OCTET_RELAY_HOST` is unset: every interface.
const DEFAULT_HOST: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
/// What to type.
const USAGE: &str = "usage: octet-relay | octet-relay probe <url>";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => run().await,
        [command, url] if command == "probe" => match probe(url).await {
            Ok(()) => {
                println!("ok");
                ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("octet-relay probe: {why}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Serves the relay as the environment says.
async fn run() -> ExitCode {
    let port = env::var("PORT").map_or(Ok(DEFAULT_PORT), |port| {
        port.trim().parse().map_err(|_| port)
    });
    let port = match port {
        Ok(port) => port,
        Err(port) => {
            eprintln!("octet-relay: PORT must be a port number, not {port:?}");
            return ExitCode::from(2);
        }
    };
    let host = match listen_host(env::var("OCTET_RELAY_HOST")) {
        Ok(host) => host,
        Err(host) => {
            eprintln!("octet-relay: OCTET_RELAY_HOST must be an IP address, not {host:?}");
            return ExitCode::from(2);
        }
    };
    let client_address_header = env::var("OCTET_RELAY_CLIENT_ADDRESS_HEADER")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let listener = match TcpListener::bind((host, port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("octet-relay: cannot listen on {host} port {port}: {error}");
            return ExitCode::FAILURE;
        }
    };
    match raise_open_files() {
        Some(files) => eprintln!("octet-relay: open files {files}"),
        None => eprintln!("octet-relay: open files unlimited"),
    }
    let config = Config {
        client_address_header,
        ..Config::default()
    };
    match serve(listener, config, stopped()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("octet-relay: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The address to listen on, from `OCTET_RELAY_HOST`: every interface when it is unset or
/// blank, else the IP address it names. What it holds otherwise, to say so.
fn listen_host(value: Result<String, VarError>) -> Result<IpAddr, String> {
    let value = match value {
        Ok(value) => value,
        Err(VarError::NotPresent) => return Ok(DEFAULT_HOST),
        Err(VarError::NotUnicode(value)) => return Err(value.to_string_lossy().into_owned()),
    };
    match value.trim() {
        "" => Ok(DEFAULT_HOST),
        host => host.parse().map_err(|_| host.to_owned()),
    }
}

/// Raises the soft open-file limit to the hard one, so the relay's ceilings bound its connections
/// rather than the platform's soft default (often 1,024): the soft limit in force after, `None`
/// when it is unlimited. A raise the system refuses is logged and leaves it as it was.
fn raise_open_files() -> Option<u64> {
    let limit = getrlimit(Resource::Nofile);
    if limit.current == limit.maximum {
        return limit.current;
    }
    let raised = Rlimit {
        current: limit.maximum,
        maximum: limit.maximum,
    };
    // Read back: some platforms clamp or refuse the limit asked for; the limit logged is read back.
    if let Err(error) = setrlimit(Resource::Nofile, raised) {
        eprintln!("octet-relay: could not raise the open-file limit: {error}");
    }
    getrlimit(Resource::Nofile).current
}

/// Resolves at `SIGTERM` (how a platform stops a container) or Ctrl-C.
async fn stopped() {
    match signal(SignalKind::terminate()) {
        Ok(mut terminate) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, net::Ipv6Addr};

    #[test]
    fn the_host_is_every_interface_unless_an_address_is_named() {
        assert_eq!(listen_host(Err(VarError::NotPresent)), Ok(DEFAULT_HOST));
        assert_eq!(listen_host(Ok("  ".to_owned())), Ok(DEFAULT_HOST));
        assert_eq!(
            listen_host(Ok(" 127.0.0.1 ".to_owned())),
            Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
        );
        assert_eq!(
            listen_host(Ok("::1".to_owned())),
            Ok(IpAddr::V6(Ipv6Addr::LOCALHOST))
        );
        for wrong in ["localhost", "127.0.0.1:8080", "0.0.0.0/0"] {
            assert_eq!(listen_host(Ok(wrong.to_owned())), Err(wrong.to_owned()));
        }
        assert!(listen_host(Err(VarError::NotUnicode(OsString::from("x")))).is_err());
    }

    #[test]
    fn the_open_file_limit_is_raised_and_never_lowered() {
        let before = getrlimit(Resource::Nofile);
        let after = raise_open_files();
        assert_eq!(getrlimit(Resource::Nofile).current, after);
        let at_least = |limit: Option<u64>, than: Option<u64>| match (limit, than) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(limit), Some(than)) => limit >= than,
        };
        assert!(at_least(after, before.current), "{after:?} < {before:?}");
        // Raised to the hard limit, unless that is unlimited (which some platforms clamp or refuse).
        assert!(after == before.maximum || before.maximum.is_none());
    }
}
