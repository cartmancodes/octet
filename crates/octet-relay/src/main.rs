//! `octet-relay`: serves the relay on `PORT` (8080 unset), on the address `OCTET_RELAY_HOST` names
//! (every interface unset), until `SIGTERM` or Ctrl-C. `OCTET_RELAY_CLIENT_ADDRESS_HEADER` names
//! the header the proxy in front writes the client's address to. `octet-relay probe <url>` checks
//! a running relay end to end, and exits 0, or prints why it failed and exits 1.
#![forbid(unsafe_code)]
use octet_relay::{Config, Limits, probe, serve};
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
    let config = Config {
        client_address_header,
        ..Config::default()
    };
    let files = raise_open_files();
    match files {
        Some(files) => eprintln!("octet-relay: open files {files}"),
        None => eprintln!("octet-relay: open files unlimited"),
    }
    if let Some(warning) = few_files(files, files_needed(&config.limits)) {
        eprintln!("{warning}");
    }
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
    let (limit, refusal) = raise(
        || getrlimit(Resource::Nofile),
        |raised| setrlimit(Resource::Nofile, raised),
    );
    if let Some(error) = refusal {
        eprintln!("octet-relay: could not raise the open-file limit: {error}");
    }
    limit
}

/// [`raise_open_files`] over the system's calls, `get` and `set`: asks `set` once for the hard
/// limit as both soft and hard, unless the soft limit already is the hard one (then it asks
/// nothing). The soft limit read back afterwards, since some platforms clamp or refuse the limit
/// asked for, and the refusal, if `set` made one.
fn raise<E>(
    get: impl Fn() -> Rlimit,
    set: impl FnOnce(Rlimit) -> Result<(), E>,
) -> (Option<u64>, Option<E>) {
    let limit = get();
    if limit.current == limit.maximum {
        return (limit.current, None);
    }
    let refusal = set(Rlimit {
        current: limit.maximum,
        maximum: limit.maximum,
    })
    .err();
    (get().current, refusal)
}

/// The open files the relay's ceilings can use at once: every socket, and every connection still
/// sending its request. A few more (the listener, the log) are not counted.
fn files_needed(limits: &Limits) -> u64 {
    u64::try_from(limits.sockets.saturating_add(limits.handshakes)).unwrap_or(u64::MAX)
}

/// The warning for an open-file `limit` below the `needed` files: the ceilings could not be
/// reached, and a connection past it fails at accept. `None` when it is enough, or unlimited.
fn few_files(limit: Option<u64>, needed: u64) -> Option<String> {
    let limit = limit.filter(|limit| *limit < needed)?;
    Some(format!(
        "octet-relay: warning: the open-file limit {limit} is below the {needed} the default \
         ceilings can use; connections past it will fail at accept (raise the hard limit, \
         e.g. --ulimit nofile=65536:65536)"
    ))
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

    fn limit(current: Option<u64>, maximum: Option<u64>) -> Rlimit {
        Rlimit { current, maximum }
    }

    /// What `raise` asked of `set`, in order, and what it came to, for a limit that reads as
    /// `before` and, once a request is made, as `after_set` (`Err` leaves it unchanged).
    fn raised(before: Rlimit, after_set: Result<(), &'static str>) -> (Vec<Rlimit>, Option<u64>) {
        let in_force = std::cell::Cell::new(before);
        let asked = std::cell::RefCell::new(Vec::new());
        let (now, _) = raise(
            || in_force.get(),
            |wanted| {
                asked.borrow_mut().push(wanted);
                after_set.inspect(|()| in_force.set(wanted))
            },
        );
        (asked.into_inner(), now)
    }

    #[test]
    fn a_lower_soft_limit_is_raised_to_the_hard_one_in_one_request() {
        let (asked, now) = raised(limit(Some(1024), Some(4096)), Ok(()));
        assert_eq!(asked, [limit(Some(4096), Some(4096))]);
        assert_eq!(now, Some(4096));
        let (asked, now) = raised(limit(Some(1024), None), Ok(()));
        assert_eq!(asked, [limit(None, None)]);
        assert_eq!(now, None);
    }

    #[test]
    fn a_limit_already_at_the_hard_one_is_left_alone() {
        for (current, maximum) in [(Some(4096), Some(4096)), (None, None)] {
            let (asked, now) = raised(limit(current, maximum), Ok(()));
            assert!(
                asked.is_empty(),
                "asked {asked:?} of {current:?}/{maximum:?}"
            );
            assert_eq!(now, current);
        }
    }

    #[test]
    fn a_refused_raise_leaves_the_limit_as_read_back_and_says_why() {
        let (asked, now) = raised(limit(Some(1024), Some(4096)), Err("refused"));
        assert_eq!(asked.len(), 1);
        assert_eq!(now, Some(1024));
        let (_, refusal) = raise(|| limit(Some(1024), Some(4096)), |_| Err("refused"));
        assert_eq!(refusal, Some("refused"));
        let (_, refusal) = raise(|| limit(Some(1024), Some(4096)), |_| Ok::<(), &str>(()));
        assert_eq!(refusal, None);
    }

    #[test]
    fn a_limit_below_what_the_ceilings_need_is_warned_of_and_one_above_it_is_not() {
        let ceilings = Limits::default();
        let needed = u64::try_from(ceilings.sockets + ceilings.handshakes).unwrap();
        assert_eq!(files_needed(&ceilings), needed);
        let warning = few_files(Some(1024), needed).expect("1,024 is too few");
        assert!(
            warning.contains("1024") && warning.contains(&needed.to_string()),
            "{warning}"
        );
        assert!(few_files(Some(needed - 1), needed).is_some());
        assert!(few_files(Some(needed), needed).is_none());
        assert!(few_files(None, needed).is_none());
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
    }
}
