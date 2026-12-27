//! The relay end to end: each test starts `serve` on `127.0.0.1:0` and talks to it as hubs and
//! phones would, over real WebSocket connections. The tests for the 10 second deadlines set up in real time
//! and then pause tokio's clock, which moves on by itself whenever every task is waiting, for the
//! wait alone: paused from the start, the clock can also jump while a loopback write is still on
//! its way (macOS delivers loopback traffic asynchronously), and fire a timer early. The rest use
//! real time, with short durations set through `Limits` where a timer is under test.
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use octet_relay::{Config, Limits, Log, probe, serve};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{Instant, pause, resume, sleep, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{
        Error, Message,
        client::IntoClientRequest,
        http::{HeaderName, HeaderValue},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The longest any one step may take before the test fails (virtual time in paused tests).
const WAIT: Duration = Duration::from_secs(30);
/// The header the address tests name.
const ADDRESS_HEADER: &str = "X-Client-Address";

/// A running relay; dropping it shuts the relay down.
struct Relay {
    addr: SocketAddr,
    _stop: oneshot::Sender<()>,
}

async fn start(config: Config) -> Relay {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local address");
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(serve(listener, config, async {
        let _ = stopped.await;
    }));
    Relay { addr, _stop: stop }
}

/// Default limits, less the per-address ones, which tests that are not about them would trip.
fn roomy_limits() -> Limits {
    Limits {
        connects_per_minute: 10_000,
        registrations_per_minute: 10_000,
        handshakes_per_address: 10_000,
        handshakes_per_ipv6_48: 10_000,
        channels_per_address: 10_000,
        sockets_per_address: 10_000,
        channels_per_ipv6_48: 10_000,
        sockets_per_ipv6_48: 10_000,
        waiting_phones_per_address: 10_000,
        ..Limits::default()
    }
}

fn roomy() -> Config {
    Config {
        limits: roomy_limits(),
        ..Config::default()
    }
}

fn with_limits(limits: Limits) -> Config {
    Config {
        limits,
        ..Config::default()
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(WAIT, future).await.expect("the step took too long")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

fn new_key() -> SigningKey {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("random bytes");
    SigningKey::from_bytes(&bytes)
}

fn channel_of(key: &SigningKey) -> String {
    hex(&Sha256::digest(key.verifying_key().as_bytes()))
}

fn hub_path(channel: &str) -> String {
    format!("/v1/hub/{channel}")
}

fn phone_path(channel: &str) -> String {
    format!("/v1/phone/{channel}")
}

fn data_path(channel: &str, id: &str) -> String {
    format!("/v1/hub/{channel}/{id}")
}

/// Opens a WebSocket at `path` with `headers`: the socket, or the HTTP status it was refused with.
async fn try_open(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> Result<Ws, u16> {
    let headers: Vec<(&str, &[u8])> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_bytes()))
        .collect();
    Box::pin(try_open_bytes(addr, path, &headers)).await
}

/// [`try_open`] with header values as bytes, which need not be text.
async fn try_open_bytes(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &[u8])],
) -> Result<Ws, u16> {
    let mut request = format!("ws://{addr}{path}")
        .into_client_request()
        .expect("request");
    for (name, value) in headers {
        request.headers_mut().append(
            HeaderName::try_from(*name).expect("header name"),
            HeaderValue::from_bytes(value).expect("header value"),
        );
    }
    match within(Box::pin(connect_async(request))).await {
        Ok((ws, _)) => Ok(ws),
        Err(Error::Http(response)) => Err(response.status().as_u16()),
        Err(error) => panic!("the upgrade failed: {error}"),
    }
}

async fn open(addr: SocketAddr, path: &str) -> Ws {
    Box::pin(try_open(addr, path, &[])).await.expect("upgraded")
}

/// The HTTP status of an upgrade to `path`: 101 when it went through.
async fn status(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> u16 {
    Box::pin(try_open(addr, path, headers))
        .await
        .map_or_else(|status| status, |_| 101)
}

/// The next text message as JSON, past pings.
async fn next_json(ws: &mut Ws) -> Value {
    within(async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).expect("JSON"),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => panic!("expected a text message, got {other:?}"),
            }
        }
    })
    .await
}

/// The next binary message, past pings.
async fn next_binary(ws: &mut Ws) -> Vec<u8> {
    within(async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Binary(bytes))) => return bytes.to_vec(),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => panic!("expected a binary message, got {other:?}"),
            }
        }
    })
    .await
}

/// Reads until the connection ends, which must carry no data: the close code it ended with, or
/// `None` when it ended without a close frame.
async fn closed_with(ws: &mut Ws) -> Option<u16> {
    within(async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(frame))) => return frame.map(|frame| u16::from(frame.code)),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(message)) => panic!("data arrived on a closing connection: {message:?}"),
                Some(Err(_)) | None => return None,
            }
        }
    })
    .await
}

fn binary(bytes: &[u8]) -> Message {
    Message::Binary(bytes.to_vec().into())
}

fn text(text: &str) -> Message {
    Message::Text(text.to_owned().into())
}

/// The challenge a fresh control connection is sent.
async fn challenge_of(control: &mut Ws) -> Vec<u8> {
    let message = next_json(control).await;
    let challenge = message["challenge"].as_str().expect("a challenge");
    assert_eq!(challenge.len(), 64, "{message}");
    assert!(
        challenge
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    unhex(challenge)
}

/// The registration answer: `signer` signs, and `key` is the key sent.
fn answer(signer: &SigningKey, key: &SigningKey, signed: &[u8]) -> Message {
    let signature = signer.sign(signed);
    text(
        &json!({
            "key": hex(key.verifying_key().as_bytes()),
            "signature": hex(&signature.to_bytes()),
        })
        .to_string(),
    )
}

fn signed(challenge: &[u8]) -> Vec<u8> {
    [b"octet-relay-v1".as_slice(), challenge].concat()
}

/// A registered control connection for `key`'s channel.
async fn register(addr: SocketAddr, key: &SigningKey) -> Ws {
    let mut control = open(addr, &hub_path(&channel_of(key))).await;
    let challenge = challenge_of(&mut control).await;
    control
        .send(answer(key, key, &signed(&challenge)))
        .await
        .expect("send");
    assert_eq!(next_json(&mut control).await, json!({"registered": true}));
    control
}

/// The connection id of the next `connect` on `control`.
async fn next_connect(control: &mut Ws) -> String {
    let message = next_json(control).await;
    let id = message["connect"].as_str().expect("a connect").to_owned();
    assert_eq!(id.len(), 32, "{message}");
    assert!(
        id.bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    id
}

/// A phone socket on `channel` and the hub data socket spliced to it.
async fn spliced(addr: SocketAddr, control: &mut Ws, channel: &str) -> (Ws, Ws) {
    let phone = open(addr, &phone_path(channel)).await;
    let id = next_connect(control).await;
    let data = open(addr, &data_path(channel, &id)).await;
    (phone, data)
}

/// A plain HTTP request to the relay: the whole response.
async fn http(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = Vec::new();
    within(stream.read_to_end(&mut response))
        .await
        .expect("read");
    String::from_utf8(response).expect("text")
}

#[tokio::test]
async fn a_hub_with_a_good_signature_registers() {
    let relay = start(roomy()).await;
    let key = new_key();
    let mut control = register(relay.addr, &key).await;
    let channel = channel_of(&key);
    let _phone = open(relay.addr, &phone_path(&channel)).await;
    next_connect(&mut control).await;
}

#[tokio::test]
async fn a_bad_signature_closes_4401() {
    let relay = start(roomy()).await;
    let key = new_key();
    let mut control = open(relay.addr, &hub_path(&channel_of(&key))).await;
    let challenge = challenge_of(&mut control).await;
    let mut wrong = signed(&challenge);
    wrong[20] ^= 1;
    control.send(answer(&key, &key, &wrong)).await.unwrap();
    assert_eq!(closed_with(&mut control).await, Some(4401));
}

#[tokio::test]
async fn a_key_that_does_not_hash_to_the_channel_closes_4401() {
    let relay = start(roomy()).await;
    let (owner, stranger) = (new_key(), new_key());
    let mut control = open(relay.addr, &hub_path(&channel_of(&owner))).await;
    let challenge = challenge_of(&mut control).await;
    control
        .send(answer(&stranger, &stranger, &signed(&challenge)))
        .await
        .unwrap();
    assert_eq!(closed_with(&mut control).await, Some(4401));
    let phone = open(relay.addr, &phone_path(&channel_of(&owner))).await;
    let mut phone = phone;
    assert_eq!(closed_with(&mut phone).await, Some(4404));
}

#[tokio::test]
async fn a_challenge_left_unanswered_closes_4408() {
    let relay = start(roomy()).await;
    // The clock starts before the connection opens: the relay takes its deadline as it sends the
    // challenge, which can come before this task sees the upgrade.
    let started = Instant::now();
    let mut control = open(relay.addr, &hub_path(&channel_of(&new_key()))).await;
    challenge_of(&mut control).await;
    pause();
    assert_eq!(closed_with(&mut control).await, Some(4408));
    assert!(
        started.elapsed() >= Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_phone_with_no_hub_closes_4404() {
    let relay = start(roomy()).await;
    let mut phone = open(relay.addr, &phone_path(&channel_of(&new_key()))).await;
    assert_eq!(closed_with(&mut phone).await, Some(4404));
}

#[tokio::test]
async fn a_phone_and_hub_are_spliced_both_ways() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    let large: Vec<u8> = (0..65_536_u32).map(|at| (at % 251) as u8).collect();
    for bytes in [b"x".as_slice(), b"\x00\x01\x02 handshake", &large] {
        phone.send(binary(bytes)).await.unwrap();
        assert_eq!(next_binary(&mut data).await, bytes);
        data.send(binary(bytes)).await.unwrap();
        assert_eq!(next_binary(&mut phone).await, bytes);
    }
    // A second phone on the same channel gets its own splice.
    let (mut other, mut other_data) = spliced(relay.addr, &mut control, &channel).await;
    other.send(binary(b"second")).await.unwrap();
    assert_eq!(next_binary(&mut other_data).await, b"second");
    data.send(binary(b"first")).await.unwrap();
    assert_eq!(next_binary(&mut phone).await, b"first");
}

#[tokio::test]
async fn closing_one_side_closes_the_other() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let normal = || {
        Some(CloseFrame {
            code: CloseCode::Normal,
            reason: "done".into(),
        })
    };

    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    phone.close(normal()).await.unwrap();
    assert_eq!(closed_with(&mut data).await, Some(1000));

    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    data.close(normal()).await.unwrap();
    assert_eq!(closed_with(&mut phone).await, Some(1000));

    // A side that goes without a close frame closes the other too.
    let (phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    drop(phone);
    assert!(closed_with(&mut data).await.is_some());
}

#[tokio::test]
async fn a_second_registration_replaces_the_first_with_4409() {
    let relay = start(roomy()).await;
    let key = new_key();
    let mut first = register(relay.addr, &key).await;
    let mut second = register(relay.addr, &key).await;
    assert_eq!(closed_with(&mut first).await, Some(4409));
    let _phone = open(relay.addr, &phone_path(&channel_of(&key))).await;
    next_connect(&mut second).await;
}

#[tokio::test]
async fn a_connection_id_is_good_once() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let _phone = open(relay.addr, &phone_path(&channel)).await;
    let id = next_connect(&mut control).await;
    let _data = open(relay.addr, &data_path(&channel, &id)).await;
    assert_eq!(
        status(relay.addr, &data_path(&channel, &id), &[]).await,
        404
    );
}

#[tokio::test]
async fn a_made_up_connection_id_is_404() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let _phone = open(relay.addr, &phone_path(&channel)).await;
    let id = next_connect(&mut control).await;
    let made_up = hex(&[7; 16]);
    assert_eq!(
        status(relay.addr, &data_path(&channel, &made_up), &[]).await,
        404
    );
    // A real id under another channel is no better.
    let other = channel_of(&new_key());
    assert_eq!(status(relay.addr, &data_path(&other, &id), &[]).await, 404);
}

#[tokio::test]
async fn an_id_from_a_replaced_registration_is_404() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut first = register(relay.addr, &key).await;
    let mut phone = open(relay.addr, &phone_path(&channel)).await;
    let id = next_connect(&mut first).await;
    let _second = register(relay.addr, &key).await;
    assert_eq!(closed_with(&mut first).await, Some(4409));
    assert!(closed_with(&mut phone).await.is_some());
    assert_eq!(
        status(relay.addr, &data_path(&channel, &id), &[]).await,
        404
    );
}

#[tokio::test]
async fn a_registrations_phones_and_data_sockets_close_when_its_control_ends() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    let mut waiting = open(relay.addr, &phone_path(&channel)).await;
    let id = next_connect(&mut control).await;
    control.close(None).await.unwrap();
    assert_eq!(closed_with(&mut phone).await, Some(1001));
    assert_eq!(closed_with(&mut data).await, Some(1001));
    assert_eq!(closed_with(&mut waiting).await, Some(1001));
    assert_eq!(
        status(relay.addr, &data_path(&channel, &id), &[]).await,
        404
    );
}

#[tokio::test]
async fn a_17th_phone_closes_4429_and_the_16_stay() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let mut phones = Vec::new();
    for _ in 0..16 {
        let phone = open(relay.addr, &phone_path(&channel)).await;
        phones.push((phone, next_connect(&mut control).await));
    }
    let mut extra = open(relay.addr, &phone_path(&channel)).await;
    assert_eq!(closed_with(&mut extra).await, Some(4429));
    for (phone, id) in &mut phones {
        let mut data = open(relay.addr, &data_path(&channel, id)).await;
        phone.send(binary(id.as_bytes())).await.unwrap();
        assert_eq!(next_binary(&mut data).await, id.as_bytes());
    }
}

#[tokio::test]
async fn the_channel_ceiling_closes_a_new_registration_4429() {
    let relay = start(with_limits(Limits {
        channels: 1,
        ..roomy_limits()
    }))
    .await;
    let (first, second) = (new_key(), new_key());
    let _held = register(relay.addr, &first).await;
    let mut control = open(relay.addr, &hub_path(&channel_of(&second))).await;
    let challenge = challenge_of(&mut control).await;
    control
        .send(answer(&second, &second, &signed(&challenge)))
        .await
        .unwrap();
    assert_eq!(closed_with(&mut control).await, Some(4429));
    // Replacing a registered channel adds none, so it is still let in.
    let mut again = register(relay.addr, &first).await;
    let _phone = open(relay.addr, &phone_path(&channel_of(&first))).await;
    next_connect(&mut again).await;
}

#[tokio::test]
async fn the_socket_ceiling_answers_503() {
    let relay = start(with_limits(Limits {
        sockets: 2,
        ..roomy_limits()
    }))
    .await;
    let (first, second) = (new_key(), new_key());
    let held = register(relay.addr, &first).await;
    let _other = register(relay.addr, &second).await;
    let no_hub = phone_path(&channel_of(&new_key()));
    assert_eq!(status(relay.addr, &no_hub, &[]).await, 503);
    drop(held);
    let started = Instant::now();
    while status(relay.addr, &no_hub, &[]).await != 101 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the seat was not given back"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

/// Whether the relay has closed `stream`: it reads the end (or a reset) within a second.
async fn closed_at_once(stream: &mut TcpStream) -> bool {
    let mut byte = [0; 1];
    matches!(
        timeout(Duration::from_secs(1), stream.read(&mut byte)).await,
        Ok(Ok(0) | Err(_))
    )
}

/// The HTTP status of an upgrade to `path`, 101 when it went through, or `None` when the relay
/// closed the connection without an answer (as it does at the handshake ceiling).
async fn status_or_closed(addr: SocketAddr, path: &str) -> Option<u16> {
    let request = format!("ws://{addr}{path}")
        .into_client_request()
        .expect("request");
    match within(Box::pin(connect_async(request))).await {
        Ok(_) => Some(101),
        Err(Error::Http(response)) => Some(response.status().as_u16()),
        Err(Error::Io(_) | Error::Protocol(_) | Error::ConnectionClosed) => None,
        Err(error) => panic!("the upgrade failed: {error}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_past_the_handshake_limit_are_dropped_at_accept() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&lines);
    let relay = start(Config {
        limits: Limits {
            handshakes: 2,
            ..roomy_limits()
        },
        log: Log::new(move |line| sink.lock().unwrap().push(line.to_owned())),
        ..Config::default()
    })
    .await;
    // Two connections that never send their request hold both places. The relay takes the
    // places as it accepts, in the order the connections came, so the third finds none.
    let mut slow = Vec::new();
    for _ in 0..2 {
        slow.push(TcpStream::connect(relay.addr).await.expect("connect"));
    }
    let mut third = TcpStream::connect(relay.addr).await.expect("connect");
    assert!(closed_at_once(&mut third).await, "the third was held");
    // Once they go, the places are free again, and so is a seat. A probe that comes before the
    // relay has seen them go is closed at accept too, and counted, so it is tried again.
    drop(slow);
    let no_hub = phone_path(&channel_of(&new_key()));
    let started = Instant::now();
    let mut closed = 0;
    loop {
        match status_or_closed(relay.addr, &no_hub).await {
            Some(101) => break,
            Some(status) => panic!("the probe was refused with {status}"),
            None => closed += 1,
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the places were not given back"
        );
        sleep(Duration::from_millis(20)).await;
    }
    drop(relay);
    let started = Instant::now();
    while !lines
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("stopped"))
    {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the relay did not stop"
        );
        sleep(Duration::from_millis(20)).await;
    }
    let lines = lines.lock().unwrap().clone();
    let counts = lines
        .iter()
        .find(|line| line.contains("sockets"))
        .expect("a counts line");
    assert!(counts.contains("handshakes 0 of 2"), "{counts}");
    let dropped = format!("dropped at the handshake ceiling {},", 1 + closed);
    assert!(counts.contains(&dropped), "{counts}");
}

#[tokio::test]
async fn a_finished_head_frees_its_handshake_slot() {
    let relay = start(with_limits(Limits {
        handshakes: 1,
        ..roomy_limits()
    }))
    .await;
    // Each upgraded socket stays open, past its head: the one place serves the next request.
    let key = new_key();
    let _control = register(relay.addr, &key).await;
    let mut phones = Vec::new();
    for _ in 0..3 {
        phones.push(open(relay.addr, &phone_path(&channel_of(&key))).await);
    }
    let response = http(relay.addr, "GET /healthz HTTP/1.1\r\nHost: relay\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    let mut idle = TcpStream::connect(relay.addr).await.expect("connect");
    assert!(!closed_at_once(&mut idle).await, "a free place was refused");
}

#[tokio::test]
async fn a_message_over_the_cap_closes() {
    let cap = Limits::default().message_bytes;
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    let at_cap = vec![1; cap];
    phone.send(binary(&at_cap)).await.unwrap();
    assert_eq!(next_binary(&mut data).await, at_cap);
    let _ = phone.send(binary(&vec![2; cap + 1])).await;
    closed_with(&mut phone).await;
    assert!(closed_with(&mut data).await.is_some());
}

#[tokio::test]
async fn a_message_at_the_cap_passes_both_ways() {
    // Far past each socket's 8 KiB read buffer: the buffer grows for it, again and again.
    let cap = Limits::default().message_bytes;
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    for round in 0..3_u8 {
        let up: Vec<u8> = (0..=250_u8).cycle().take(cap).map(|b| b ^ round).collect();
        phone.send(binary(&up)).await.unwrap();
        assert_eq!(next_binary(&mut data).await, up);
        let down: Vec<u8> = (0..=240_u8).cycle().take(cap).map(|b| b ^ round).collect();
        data.send(binary(&down)).await.unwrap();
        assert_eq!(next_binary(&mut phone).await, down);
    }
}

#[tokio::test]
async fn a_text_message_on_data_closes() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;

    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    data.send(text("{}")).await.unwrap();
    assert!(closed_with(&mut data).await.is_some());
    assert!(closed_with(&mut phone).await.is_some());

    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    phone.send(text("{}")).await.unwrap();
    assert!(closed_with(&mut phone).await.is_some());
    assert!(closed_with(&mut data).await.is_some());
}

#[tokio::test]
#[expect(
    non_snake_case,
    reason = "KiB is the unit's name; the plan names the test so"
)]
async fn a_control_message_over_1_KiB_closes() {
    let relay = start(roomy()).await;
    let key = new_key();
    let mut control = register(relay.addr, &key).await;
    // An unknown message of exactly 1 KiB is ignored.
    let at_limit = json!({"pad": "x".repeat(1024 - 10)}).to_string();
    assert_eq!(at_limit.len(), 1024);
    control.send(text(&at_limit)).await.unwrap();
    let _phone = open(relay.addr, &phone_path(&channel_of(&key))).await;
    next_connect(&mut control).await;
    let over = json!({"pad": "x".repeat(1025 - 10)}).to_string();
    control.send(text(&over)).await.unwrap();
    assert!(closed_with(&mut control).await.is_some());
}

#[tokio::test]
async fn an_unspliced_phone_closes_4408() {
    let relay = start(roomy()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let started = Instant::now();
    let mut phone = open(relay.addr, &phone_path(&channel)).await;
    let id = next_connect(&mut control).await;
    pause();
    assert_eq!(closed_with(&mut phone).await, Some(4408));
    assert!(
        started.elapsed() >= Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    resume();
    assert_eq!(
        status(relay.addr, &data_path(&channel, &id), &[]).await,
        404
    );
}

#[tokio::test]
async fn a_silent_connection_is_dropped_after_two_pings() {
    let every = Duration::from_millis(100);
    let relay = start(with_limits(Limits {
        ping_every: every,
        ..roomy_limits()
    }))
    .await;
    let (silent_key, chatty_key) = (new_key(), new_key());
    let mut silent = register(relay.addr, &silent_key).await;
    let mut chatty = register(relay.addr, &chatty_key).await;
    // The chatty hub reads, so its pings are answered; the silent one reads nothing.
    let reading = async {
        while let Some(Ok(message)) = chatty.next().await {
            assert!(
                matches!(message, Message::Ping(_)),
                "unexpected {message:?}"
            );
        }
    };
    assert!(
        timeout(every * 6, reading).await.is_err(),
        "the chatty hub was dropped"
    );
    let mut pings = 0;
    let ended = within(async {
        loop {
            match silent.next().await {
                Some(Ok(Message::Ping(_))) => pings += 1,
                Some(Ok(Message::Close(frame))) => return frame.map(|frame| u16::from(frame.code)),
                Some(Ok(message)) => panic!("unexpected {message:?}"),
                Some(Err(_)) | None => return None,
            }
        }
    })
    .await;
    assert_eq!(pings, 2);
    assert_eq!(ended, Some(4408));
    let _phone = open(relay.addr, &phone_path(&channel_of(&chatty_key))).await;
    next_connect(&mut chatty).await;
}

#[tokio::test]
async fn the_byte_rate_limit_delays_but_delivers_a_burst() {
    let relay = start(with_limits(Limits {
        bytes_per_second: 200_000,
        burst_bytes: 200_000,
        ..roomy_limits()
    }))
    .await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    let messages: Vec<Vec<u8>> = (0..8_u8).map(|at| vec![at; 50_000]).collect();
    let started = Instant::now();
    let sending = async {
        for message in &messages {
            phone.send(binary(message)).await.unwrap();
        }
    };
    let receiving = async {
        let mut burst_at = None;
        for (at, message) in messages.iter().enumerate() {
            assert_eq!(&next_binary(&mut data).await, message);
            if at == 3 {
                burst_at = Some(started.elapsed());
            }
        }
        (burst_at.unwrap(), started.elapsed())
    };
    let ((), (burst, all)) = tokio::join!(sending, receiving);
    // The first 200,000 bytes are the burst and pass at once; the next 200,000 wait for the rate.
    assert!(
        burst < Duration::from_millis(500),
        "the burst took {burst:?}"
    );
    assert!(
        all >= Duration::from_millis(700),
        "everything took only {all:?}"
    );
}

#[tokio::test]
async fn connects_per_address_are_limited() {
    let limits = Limits {
        connects_per_minute: 2,
        ..roomy_limits()
    };
    let no_hub = phone_path(&channel_of(&new_key()));
    let phone_from = async |addr: SocketAddr, address: &str| {
        let mut phone = try_open(addr, &no_hub, &[(ADDRESS_HEADER, address)])
            .await
            .unwrap();
        closed_with(&mut phone).await
    };

    // Unset: the socket's address is counted and the header means nothing.
    let relay = start(with_limits(limits.clone())).await;
    assert_eq!(phone_from(relay.addr, "198.51.100.1").await, Some(4404));
    assert_eq!(phone_from(relay.addr, "198.51.100.2").await, Some(4404));
    assert_eq!(phone_from(relay.addr, "198.51.100.3").await, Some(4429));

    // Set: the header's address is counted.
    let relay = start(Config {
        limits,
        client_address_header: Some(ADDRESS_HEADER.to_owned()),
        ..Config::default()
    })
    .await;
    assert_eq!(phone_from(relay.addr, "198.51.100.1").await, Some(4404));
    assert_eq!(phone_from(relay.addr, "198.51.100.1").await, Some(4404));
    assert_eq!(phone_from(relay.addr, "198.51.100.1").await, Some(4429));
    assert_eq!(phone_from(relay.addr, "198.51.100.2").await, Some(4404));
}

#[tokio::test]
async fn registrations_per_address_are_limited() {
    let relay = start(with_limits(Limits {
        registrations_per_minute: 1,
        ..roomy_limits()
    }))
    .await;
    let _held = register(relay.addr, &new_key()).await;
    let mut refused = open(relay.addr, &hub_path(&channel_of(&new_key()))).await;
    assert_eq!(closed_with(&mut refused).await, Some(4429));
}

#[tokio::test]
async fn the_last_address_in_the_header_is_the_one_counted() {
    let relay = start(Config {
        limits: Limits {
            connects_per_minute: 1,
            ..roomy_limits()
        },
        client_address_header: Some("X-Forwarded-For".to_owned()),
        ..Config::default()
    })
    .await;
    let no_hub = phone_path(&channel_of(&new_key()));
    let phone_from = async |forwarded: &str| {
        let mut phone = try_open(relay.addr, &no_hub, &[("X-Forwarded-For", forwarded)])
            .await
            .unwrap();
        closed_with(&mut phone).await
    };
    assert_eq!(phone_from("198.51.100.7, 203.0.113.1").await, Some(4404));
    assert_eq!(phone_from("203.0.113.1, 198.51.100.8").await, Some(4404));
    assert_eq!(phone_from("198.51.100.9,203.0.113.1").await, Some(4429));
}

#[tokio::test]
async fn an_origin_of_another_host_is_403_and_the_relays_own_is_not() {
    let relay = start(roomy()).await;
    let no_hub = phone_path(&channel_of(&new_key()));
    let own = format!("http://{}", relay.addr);
    for foreign in ["https://evil.example", "null", "http://127.0.0.2"] {
        assert_eq!(
            status(relay.addr, &no_hub, &[("Origin", foreign)]).await,
            403,
            "{foreign}"
        );
    }
    assert_eq!(status(relay.addr, &no_hub, &[("Origin", &own)]).await, 101);
    assert_eq!(status(relay.addr, &no_hub, &[]).await, 101);
}

#[tokio::test]
async fn healthz_answers_and_any_other_path_is_404() {
    let relay = start(roomy()).await;
    let response = http(relay.addr, "GET /healthz HTTP/1.1\r\nHost: relay\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    assert!(response.ends_with("\r\n\r\nok"), "{response}");
    for path in ["/", "/healthzz", "/v1/hub", "/v1/phone/", "/v1/pair"] {
        let response = http(
            relay.addr,
            &format!("GET {path} HTTP/1.1\r\nHost: relay\r\n\r\n"),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 404 "), "{path}: {response}");
    }
    let channel = channel_of(&new_key());
    let id = hex(&[1; 16]);
    for path in [
        "/nowhere".to_owned(),
        format!("/v1/phone/{}", channel.to_uppercase()),
        format!("/v1/phone/{}", &channel[1..]),
        format!("/v1/hub/{channel}/{id}/more"),
        format!("/v1/hub/{channel}/{}", &id[1..]),
        format!("/v1/hub/{channel}?x=1"),
    ] {
        assert_eq!(status(relay.addr, &path, &[]).await, 404, "{path}");
    }
}

#[tokio::test]
async fn logs_carry_no_channel_id_or_address() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&lines);
    let address = "203.0.113.77";
    let relay = start(Config {
        limits: Limits {
            phones_per_channel: 1,
            ..roomy_limits()
        },
        client_address_header: Some(ADDRESS_HEADER.to_owned()),
        log: Log::new(move |line| sink.lock().unwrap().push(line.to_owned())),
    })
    .await;
    let from = [(ADDRESS_HEADER, address)];
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let mut phone = try_open(relay.addr, &phone_path(&channel), &from)
        .await
        .unwrap();
    let id = next_connect(&mut control).await;
    let mut data = open(relay.addr, &data_path(&channel, &id)).await;
    phone.send(binary(b"hi")).await.unwrap();
    assert_eq!(next_binary(&mut data).await, b"hi");
    let mut extra = try_open(relay.addr, &phone_path(&channel), &from)
        .await
        .unwrap();
    assert_eq!(closed_with(&mut extra).await, Some(4429));
    assert_eq!(
        status(relay.addr, &data_path(&channel, &id), &from).await,
        404
    );
    let mut stranger = open(relay.addr, &hub_path(&channel)).await;
    let challenge = challenge_of(&mut stranger).await;
    let other = new_key();
    stranger
        .send(answer(&other, &other, &signed(&challenge)))
        .await
        .unwrap();
    assert_eq!(closed_with(&mut stranger).await, Some(4401));
    phone.close(None).await.unwrap();
    closed_with(&mut data).await;
    control.close(None).await.unwrap();
    closed_with(&mut control).await;
    // Stopping writes the counts.
    drop(relay);
    let started = Instant::now();
    while !lines
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("stopped"))
    {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the relay did not stop"
        );
        sleep(Duration::from_millis(20)).await;
    }

    let lines = lines.lock().unwrap().clone();
    let counts = lines
        .iter()
        .find(|line| line.contains("sockets"))
        .expect("a counts line");
    assert!(counts.contains("bad registrations 1"), "{counts}");
    assert!(counts.contains(", spliced 1,"), "{counts}");
    assert!(counts.contains("refused by a limit 1,"), "{counts}");
    for line in &lines {
        for secret in [
            channel.as_str(),
            &channel[..16],
            id.as_str(),
            address,
            "127.0.0.1",
        ] {
            assert!(!line.contains(secret), "{line:?} names {secret}");
        }
    }
}

#[tokio::test]
async fn the_probe_passes_against_a_running_relay_and_fails_against_a_closed_port() {
    let relay = start(roomy()).await;
    probe(&format!("ws://{}", relay.addr)).await.unwrap();
    probe(&format!("ws://{}/", relay.addr)).await.unwrap();

    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let why = probe(&format!("ws://{addr}")).await.unwrap_err();
    assert!(!why.is_empty());
}

/// A byte rate low enough that 10,000 bytes past a 5,000 byte burst take a quarter second.
fn slow_rate() -> Config {
    with_limits(Limits {
        bytes_per_second: 20_000,
        burst_bytes: 5_000,
        ..roomy_limits()
    })
}

/// Sends a ping after `before` and waits for its pong: how long the relay took to read its way
/// to the ping. Its pong is written by the relay's WebSocket layer only when it reads the ping.
async fn pong_after(socket: &mut Ws, before: Vec<Message>) -> Duration {
    let started = Instant::now();
    for message in before {
        socket.send(message).await.expect("send");
    }
    socket
        .send(Message::Ping(b"rate".to_vec().into()))
        .await
        .expect("ping");
    within(async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Pong(payload))) if payload.as_ref() == b"rate" => return,
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Text(_))) => {}
                other => panic!("expected the pong, got {other:?}"),
            }
        }
    })
    .await;
    started.elapsed()
}

/// Ten unknown control messages of 1,000 bytes each: 10,000 bytes.
fn junk() -> Vec<Message> {
    let pad = json!({"pad": "x".repeat(1000 - 10)}).to_string();
    assert_eq!(pad.len(), 1000);
    (0..10).map(|_| text(&pad)).collect()
}

#[tokio::test]
async fn a_control_socket_is_held_to_the_byte_rate() {
    let relay = start(slow_rate()).await;
    let key = new_key();

    // Before registering: the challenge is still unanswered.
    let mut control = open(relay.addr, &hub_path(&channel_of(&key))).await;
    let challenge = challenge_of(&mut control).await;
    let took = pong_after(&mut control, junk()).await;
    assert!(took >= Duration::from_millis(200), "read at once: {took:?}");
    control
        .send(answer(&key, &key, &signed(&challenge)))
        .await
        .expect("send");
    assert_eq!(next_json(&mut control).await, json!({"registered": true}));

    // Registered: a fresh burst has refilled by now only if the meter is per connection and
    // time has passed; wait it out, then the same again.
    sleep(Duration::from_millis(300)).await;
    let took = pong_after(&mut control, junk()).await;
    assert!(took >= Duration::from_millis(200), "read at once: {took:?}");
    let _phone = open(relay.addr, &phone_path(&channel_of(&key))).await;
    next_connect(&mut control).await;
}

#[tokio::test]
async fn pings_on_a_spliced_socket_are_held_to_the_byte_rate() {
    let relay = start(slow_rate()).await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let (mut phone, mut data) = spliced(relay.addr, &mut control, &channel).await;
    // 80 pings of 125 bytes (the most a ping may carry): 10,000 bytes of control frames.
    let started = Instant::now();
    for _ in 0..80 {
        phone
            .send(Message::Ping(vec![0; 125].into()))
            .await
            .expect("ping");
    }
    phone.send(binary(b"after the pings")).await.expect("send");
    let reading = async {
        // The phone must read too, so the relay's pongs to it do not back up.
        let draining = async { while let Some(Ok(_)) = phone.next().await {} };
        tokio::select! {
            () = draining => panic!("the phone's connection ended"),
            bytes = next_binary(&mut data) => bytes,
        }
    };
    assert_eq!(reading.await, b"after the pings");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(200), "read at once: {took:?}");
}

/// The close code of a phone socket to a channel with no hub, opened with `headers`.
/// Refused before the upgrade, the HTTP status instead.
async fn phone_with(addr: SocketAddr, headers: &[(&str, &str)]) -> Option<u16> {
    let no_hub = phone_path(&channel_of(&new_key()));
    match try_open(addr, &no_hub, headers).await {
        Ok(mut phone) => closed_with(&mut phone).await,
        Err(status) => Some(status),
    }
}

/// A relay that counts addresses by [`ADDRESS_HEADER`], allowing `per_minute` phone connects
/// to each.
async fn counting_by_header(per_minute: u32) -> Relay {
    start(Config {
        limits: Limits {
            connects_per_minute: per_minute,
            ..roomy_limits()
        },
        client_address_header: Some(ADDRESS_HEADER.to_owned()),
        ..Config::default()
    })
    .await
}

#[tokio::test]
async fn a_header_value_that_is_not_an_address_counts_as_the_peer() {
    let relay = counting_by_header(3).await;
    // Text that is no address, a zone id, junk and a missing header all fall back to the
    // socket's peer (here 127.0.0.1), so they share one allowance and cannot pick keys.
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "unknown")]).await,
        Some(4404)
    );
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "fe80::1%en0")]).await,
        Some(4404)
    );
    assert_eq!(phone_with(relay.addr, &[]).await, Some(4404));
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "x-1")]).await,
        Some(4429)
    );
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "198.51.100.1, ")]).await,
        Some(4429)
    );
    // A real address still has an allowance of its own.
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "198.51.100.1")]).await,
        Some(4404)
    );
}

#[tokio::test]
async fn of_several_header_lines_the_last_is_the_one_counted() {
    let relay = counting_by_header(1).await;
    let (first, second) = (
        (ADDRESS_HEADER, "198.51.100.5"),
        (ADDRESS_HEADER, "198.51.100.6"),
    );
    assert_eq!(phone_with(relay.addr, &[first, second]).await, Some(4404));
    assert_eq!(phone_with(relay.addr, &[second]).await, Some(4429));
    assert_eq!(phone_with(relay.addr, &[second, first]).await, Some(4404));
    // A last line that is not text, to which a proxy appended the address it saw, is still the
    // last line: it counts as the socket's peer (127.0.0.1), never as the client's earlier line.
    let no_hub = phone_path(&channel_of(&new_key()));
    let mut phone = try_open_bytes(
        relay.addr,
        &no_hub,
        &[
            (ADDRESS_HEADER, b"198.51.100.7"),
            (ADDRESS_HEADER, b"\xff, 198.51.100.8"),
        ],
    )
    .await
    .expect("upgraded");
    assert_eq!(closed_with(&mut phone).await, Some(4404));
    assert_eq!(
        phone_with(relay.addr, &[(ADDRESS_HEADER, "198.51.100.7")]).await,
        Some(4404),
        "counted under the client's own line"
    );
    assert_eq!(phone_with(relay.addr, &[]).await, Some(4429));
}

#[tokio::test]
async fn an_ipv6_address_counts_by_its_64_and_a_mapped_ipv4_as_the_ipv4() {
    let relay = counting_by_header(1).await;
    let from = async |address: &str| phone_with(relay.addr, &[(ADDRESS_HEADER, address)]).await;
    assert_eq!(from("2001:db8:1:2::1").await, Some(4404));
    assert_eq!(from("2001:db8:1:2:ffff::9").await, Some(4429));
    assert_eq!(from("[2001:db8:1:2::5]:443").await, Some(4429));
    assert_eq!(from("2001:db8:1:3::1").await, Some(4404));
    assert_eq!(from("198.51.100.4").await, Some(4404));
    assert_eq!(from("::ffff:198.51.100.4").await, Some(4429));
    assert_eq!(from("198.51.100.4:5555").await, Some(4429));
}

/// The next text message as JSON, past pings, or how the connection ended: its close code, or
/// `None` with no close frame.
async fn text_or_close(ws: &mut Ws) -> Result<Value, Option<u16>> {
    within(async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    return Ok(serde_json::from_str(&text).expect("JSON"));
                }
                Some(Ok(Message::Close(frame))) => {
                    return Err(frame.map(|frame| u16::from(frame.code)));
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(message)) => panic!("expected a text message, got {message:?}"),
                Some(Err(_)) | None => return Err(None),
            }
        }
    })
    .await
}

/// A control connection opened with `headers` that has been sent its challenge (and holds a
/// socket while it goes unanswered), or the close code it was refused with (the HTTP status,
/// refused before the upgrade).
async fn try_control(addr: SocketAddr, headers: &[(&str, &str)]) -> Result<Ws, Option<u16>> {
    let path = hub_path(&channel_of(&new_key()));
    let mut control = try_open(addr, &path, headers).await.map_err(Some)?;
    let message = text_or_close(&mut control).await?;
    assert!(message["challenge"].is_string(), "{message}");
    Ok(control)
}

/// Registers `key`'s channel from a connection opened with `headers`: the registered control
/// connection, or the close code it was refused with (the HTTP status, refused before the
/// upgrade).
async fn try_register(
    addr: SocketAddr,
    key: &SigningKey,
    headers: &[(&str, &str)],
) -> Result<Ws, Option<u16>> {
    let path = hub_path(&channel_of(key));
    let mut control = try_open(addr, &path, headers).await.map_err(Some)?;
    let message = text_or_close(&mut control).await?;
    let challenge = unhex(message["challenge"].as_str().expect("a challenge"));
    control
        .send(answer(key, key, &signed(&challenge)))
        .await
        .expect("send");
    let message = text_or_close(&mut control).await?;
    assert_eq!(message, json!({"registered": true}));
    Ok(control)
}

/// A relay that counts addresses by [`ADDRESS_HEADER`], with `limits`.
async fn by_header(limits: Limits) -> Relay {
    start(Config {
        limits,
        client_address_header: Some(ADDRESS_HEADER.to_owned()),
        ..Config::default()
    })
    .await
}

#[tokio::test]
async fn one_address_holds_at_most_its_channels() {
    let relay = by_header(Limits {
        channels_per_address: 2,
        ..roomy_limits()
    })
    .await;
    let from = [(ADDRESS_HEADER, "198.51.100.1")];
    let (first, second, third) = (new_key(), new_key(), new_key());
    let _first = try_register(relay.addr, &first, &from).await.unwrap();
    let mut second_control = try_register(relay.addr, &second, &from).await.unwrap();
    assert_eq!(
        try_register(relay.addr, &third, &from).await.err(),
        Some(Some(4429))
    );
    assert_eq!(
        try_register(relay.addr, &new_key(), &[(ADDRESS_HEADER, "198.51.100.2")])
            .await
            .err(),
        None,
        "another address has channels of its own"
    );
    // Replacing a channel the address holds adds none.
    let _again = try_register(relay.addr, &first, &from).await.unwrap();
    // A registration that ends gives its channel back.
    second_control.close(None).await.unwrap();
    closed_with(&mut second_control).await;
    let started = Instant::now();
    while try_register(relay.addr, &third, &from).await.is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the channel was not given back"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_ipv6_48_holds_at_most_its_channels_and_ipv4_has_no_48() {
    let relay = by_header(Limits {
        channels_per_ipv6_48: 2,
        ..roomy_limits()
    })
    .await;
    let mut held = Vec::new();
    for address in ["2001:db8:1:1::1", "2001:db8:1:2::1"] {
        let from = [(ADDRESS_HEADER, address)];
        held.push(try_register(relay.addr, &new_key(), &from).await.unwrap());
    }
    let same_48 = [(ADDRESS_HEADER, "2001:db8:1:3::1")];
    assert_eq!(
        try_register(relay.addr, &new_key(), &same_48).await.err(),
        Some(Some(4429))
    );
    for address in [
        "2001:db8:2:1::1",
        "198.51.100.1",
        "198.51.100.1",
        "198.51.100.1",
    ] {
        let from = [(ADDRESS_HEADER, address)];
        held.push(try_register(relay.addr, &new_key(), &from).await.unwrap());
    }
}

#[tokio::test]
async fn one_address_holds_at_most_its_sockets_and_a_48_its_own() {
    let relay = by_header(Limits {
        sockets_per_address: 3,
        sockets_per_ipv6_48: 5,
        ..roomy_limits()
    })
    .await;
    let mut held = Vec::new();
    let from = [(ADDRESS_HEADER, "198.51.100.1")];
    for _ in 0..3 {
        held.push(try_control(relay.addr, &from).await.unwrap());
    }
    assert_eq!(try_control(relay.addr, &from).await.err(), Some(Some(429)));
    assert_eq!(phone_with(relay.addr, &from).await, Some(429));
    held.push(
        try_control(relay.addr, &[(ADDRESS_HEADER, "198.51.100.2")])
            .await
            .unwrap(),
    );
    // Three from one /64 and two from another fill their /48.
    for address in ["2001:db8:1:1::1", "2001:db8:1:1::2", "2001:db8:1:1::3"] {
        let from = [(ADDRESS_HEADER, address)];
        held.push(try_control(relay.addr, &from).await.unwrap());
    }
    let other_64 = [(ADDRESS_HEADER, "2001:db8:1:2::1")];
    for _ in 0..2 {
        held.push(try_control(relay.addr, &other_64).await.unwrap());
    }
    assert_eq!(
        try_control(relay.addr, &other_64).await.err(),
        Some(Some(429))
    );
    held.push(
        try_control(relay.addr, &[(ADDRESS_HEADER, "2001:db8:2:1::1")])
            .await
            .unwrap(),
    );
}

/// Waits until `address` can hold its one channel and its two sockets again, and no more: what
/// a connection from it held has been given back, and its caps still hold.
async fn holds_again(addr: SocketAddr, address: &str) {
    let from = [(ADDRESS_HEADER, address)];
    let started = Instant::now();
    loop {
        if let Ok(registered) = try_register(addr, &new_key(), &from).await
            && let Ok(second) = try_control(addr, &from).await
        {
            assert_eq!(
                try_control(addr, &from).await.err(),
                Some(Some(429)),
                "{address} holds more than its two sockets"
            );
            drop((registered, second));
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{address} did not get back what it held"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

/// One channel and two sockets for each address and each IPv6 /48: one count left behind
/// would refuse its address for good.
fn tight() -> Limits {
    Limits {
        channels_per_address: 1,
        sockets_per_address: 2,
        channels_per_ipv6_48: 1,
        sockets_per_ipv6_48: 2,
        ..roomy_limits()
    }
}

#[tokio::test]
async fn every_way_a_control_connection_ends_gives_back_what_its_address_held() {
    let relay = by_header(tight()).await;
    let addr = relay.addr;
    // Each hub comes from an IPv6 address in a /48 of its own.
    let hub = |n: u16| format!("2001:db8:{n:x}::1");
    let open_from = async |path: &str, address: &str| {
        try_open(addr, path, &[(ADDRESS_HEADER, address)])
            .await
            .expect("upgraded")
    };

    // A hub closes its control connection.
    let mut control = try_register(addr, &new_key(), &[(ADDRESS_HEADER, &hub(1))])
        .await
        .unwrap();
    control.close(None).await.unwrap();
    closed_with(&mut control).await;

    // A registration replaced from another address (4409), and then the newer one closed.
    let key = new_key();
    let mut old = try_register(addr, &key, &[(ADDRESS_HEADER, &hub(2))])
        .await
        .unwrap();
    let mut newer = try_register(addr, &key, &[(ADDRESS_HEADER, &hub(3))])
        .await
        .unwrap();
    assert_eq!(closed_with(&mut old).await, Some(4409));
    newer.close(None).await.unwrap();
    closed_with(&mut newer).await;

    // A bad registration (4401).
    let mut stranger = open_from(&hub_path(&channel_of(&key)), &hub(4)).await;
    let challenge = challenge_of(&mut stranger).await;
    let other = new_key();
    stranger
        .send(answer(&other, &other, &signed(&challenge)))
        .await
        .unwrap();
    assert_eq!(closed_with(&mut stranger).await, Some(4401));

    // A registered hub that drops its connection with no close.
    let control = try_register(addr, &new_key(), &[(ADDRESS_HEADER, &hub(5))])
        .await
        .unwrap();
    drop(control);

    // Binary on a control connection (1003), and control text over its cap (1009).
    let mut control = try_register(addr, &new_key(), &[(ADDRESS_HEADER, &hub(6))])
        .await
        .unwrap();
    control.send(binary(b"no")).await.unwrap();
    assert_eq!(closed_with(&mut control).await, Some(1003));
    let mut control = try_register(addr, &new_key(), &[(ADDRESS_HEADER, &hub(7))])
        .await
        .unwrap();
    control.send(text(&"x".repeat(2048))).await.unwrap();
    assert_eq!(closed_with(&mut control).await, Some(1009));

    for n in 1..=7 {
        holds_again(addr, &hub(n)).await;
    }
}

#[tokio::test]
async fn every_way_a_phone_or_data_connection_ends_gives_back_what_its_address_held() {
    let relay = by_header(tight()).await;
    let addr = relay.addr;
    // Hubs come from IPv6 addresses, each in a /48 of its own, and phones from IPv4 ones.
    let hub = |n: u16| format!("2001:db8:{n:x}::1");
    let phone = |n: u8| format!("198.51.100.{n}");
    let open_from = async |path: &str, address: &str| {
        try_open(addr, path, &[(ADDRESS_HEADER, address)])
            .await
            .expect("upgraded")
    };

    // A phone with no hub (4404).
    assert_eq!(
        phone_with(addr, &[(ADDRESS_HEADER, &phone(1))]).await,
        Some(4404)
    );

    // Sockets refused by the address's own cap (429), and then the two it held closed.
    let crowded = hub(8);
    let held = [
        try_control(addr, &[(ADDRESS_HEADER, &crowded)])
            .await
            .unwrap(),
        try_control(addr, &[(ADDRESS_HEADER, &crowded)])
            .await
            .unwrap(),
    ];
    for _ in 0..3 {
        assert_eq!(
            try_control(addr, &[(ADDRESS_HEADER, &crowded)]).await.err(),
            Some(Some(429))
        );
    }
    for mut control in held {
        control.close(None).await.unwrap();
        closed_with(&mut control).await;
    }

    // A data connection with a made-up id (404 before the upgrade).
    let key = new_key();
    let mut control = try_register(addr, &key, &[(ADDRESS_HEADER, &hub(9))])
        .await
        .unwrap();
    let made_up = data_path(&channel_of(&key), &hex(&[7; 16]));
    assert_eq!(
        status(addr, &made_up, &[(ADDRESS_HEADER, &hub(9))]).await,
        404
    );

    // Splices: ended by the phone, by the hub's data connection, by the registration, and by
    // a phone that drops with no close; and a waiting phone whose registration ends. Each data
    // connection comes from an address of its own (an id, not an address, admits it), so none
    // waits for the one before to finish closing.
    let channel = channel_of(&key);
    let splice = async |control: &mut Ws, channel: &str, hub: &str, phone: &str| {
        let phone = open_from(&phone_path(channel), phone).await;
        let id = next_connect(control).await;
        let data = open_from(&data_path(channel, &id), hub).await;
        (phone, data)
    };
    let (mut phone_socket, mut data) = splice(&mut control, &channel, &hub(11), &phone(2)).await;
    phone_socket.close(None).await.unwrap();
    closed_with(&mut phone_socket).await;
    closed_with(&mut data).await;
    let (mut phone_socket, mut data) = splice(&mut control, &channel, &hub(12), &phone(3)).await;
    data.close(None).await.unwrap();
    closed_with(&mut data).await;
    closed_with(&mut phone_socket).await;
    let (phone_socket, mut data) = splice(&mut control, &channel, &hub(13), &phone(4)).await;
    drop(phone_socket);
    assert_eq!(closed_with(&mut data).await, Some(1001));
    let (mut phone_socket, mut data) = splice(&mut control, &channel, &hub(14), &phone(5)).await;
    control.close(None).await.unwrap();
    closed_with(&mut control).await;
    assert_eq!(closed_with(&mut phone_socket).await, Some(1001));
    assert_eq!(closed_with(&mut data).await, Some(1001));
    let mut control = try_register(addr, &key, &[(ADDRESS_HEADER, &hub(10))])
        .await
        .unwrap();
    let mut waiting = open_from(&phone_path(&channel), &phone(6)).await;
    next_connect(&mut control).await;
    drop(control);
    assert_eq!(closed_with(&mut waiting).await, Some(1001));

    for n in 8..=14 {
        holds_again(addr, &hub(n)).await;
    }
    for n in 1..=6 {
        holds_again(addr, &phone(n)).await;
    }
}

#[tokio::test]
async fn connections_that_time_out_give_back_what_their_address_held() {
    let relay = by_header(Limits {
        unspliced: Duration::from_millis(300),
        ..tight()
    })
    .await;
    let addr = relay.addr;
    // A challenge left unanswered (4408).
    let mut control = try_control(addr, &[(ADDRESS_HEADER, "2001:db8:1::1")])
        .await
        .unwrap();
    assert_eq!(closed_with(&mut control).await, Some(4408));
    // A phone whose hub never connects (4408).
    let key = new_key();
    let mut control = try_register(addr, &key, &[(ADDRESS_HEADER, "2001:db8:2::1")])
        .await
        .unwrap();
    let mut phone = try_open(
        addr,
        &phone_path(&channel_of(&key)),
        &[(ADDRESS_HEADER, "198.51.100.1")],
    )
    .await
    .unwrap();
    next_connect(&mut control).await;
    assert_eq!(closed_with(&mut phone).await, Some(4408));
    drop(control);
    holds_again(addr, "2001:db8:1::1").await;
    holds_again(addr, "2001:db8:2::1").await;
    holds_again(addr, "198.51.100.1").await;
}

#[tokio::test]
async fn silent_connections_give_back_what_their_address_held() {
    let relay = by_header(Limits {
        ping_every: Duration::from_millis(100),
        ..tight()
    })
    .await;
    let addr = relay.addr;
    // A registered hub that stops answering pings, and a splice whose two sides do: nothing is
    // read on them, so no pong goes back.
    let silent = try_register(addr, &new_key(), &[(ADDRESS_HEADER, "2001:db8:1::1")])
        .await
        .unwrap();
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = try_register(addr, &key, &[(ADDRESS_HEADER, "2001:db8:2::1")])
        .await
        .unwrap();
    let phone = try_open(
        addr,
        &phone_path(&channel),
        &[(ADDRESS_HEADER, "198.51.100.1")],
    )
    .await
    .unwrap();
    let id = next_connect(&mut control).await;
    let data = try_open(
        addr,
        &data_path(&channel, &id),
        &[(ADDRESS_HEADER, "2001:db8:2::1")],
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(800)).await;
    let mut silent = silent;
    assert_eq!(closed_with(&mut silent).await, Some(4408));
    let mut sockets = [control, phone, data];
    for socket in &mut sockets {
        closed_with(socket).await;
    }
    holds_again(addr, "2001:db8:1::1").await;
    holds_again(addr, "2001:db8:2::1").await;
    holds_again(addr, "198.51.100.1").await;
}

#[tokio::test]
async fn one_address_holds_at_most_two_of_a_channels_waiting_places() {
    let relay = by_header(Limits {
        waiting_phones_per_address: 2,
        ..roomy_limits()
    })
    .await;
    let key = new_key();
    let channel = channel_of(&key);
    let mut control = register(relay.addr, &key).await;
    let phone_from = async |address: &str| {
        try_open(
            relay.addr,
            &phone_path(&channel),
            &[(ADDRESS_HEADER, address)],
        )
        .await
        .expect("upgraded")
    };
    let mut waiting = Vec::new();
    for _ in 0..2 {
        waiting.push(phone_from("198.51.100.1").await);
        next_connect(&mut control).await;
    }
    let mut third = phone_from("198.51.100.1").await;
    assert_eq!(closed_with(&mut third).await, Some(4429));
    waiting.push(phone_from("198.51.100.2").await);
    let id = next_connect(&mut control).await;
    // The same /64 is the same address.
    for address in ["2001:db8:1:1::1", "2001:db8:1:1:ffff::2"] {
        waiting.push(phone_from(address).await);
        next_connect(&mut control).await;
    }
    let mut third = phone_from("2001:db8:1:1::3").await;
    assert_eq!(closed_with(&mut third).await, Some(4429));
    // A spliced place no longer waits, so its address may have another waiting.
    let _data = open(relay.addr, &data_path(&channel, &id)).await;
    waiting.push(phone_from("198.51.100.2").await);
    next_connect(&mut control).await;
    waiting.push(phone_from("198.51.100.2").await);
    next_connect(&mut control).await;
    let mut third = phone_from("198.51.100.2").await;
    assert_eq!(closed_with(&mut third).await, Some(4429));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_peer_holds_at_most_its_handshakes_when_no_header_is_set() {
    let relay = start(with_limits(Limits {
        handshakes_per_address: 2,
        ..roomy_limits()
    }))
    .await;
    // Two connections from 127.0.0.1 that never send their request hold its two places; the
    // relay-wide ceiling (2,000) is far off.
    let mut slow = Vec::new();
    for _ in 0..2 {
        slow.push(TcpStream::connect(relay.addr).await.expect("connect"));
    }
    for _ in 0..2 {
        let mut more = TcpStream::connect(relay.addr).await.expect("connect");
        assert!(closed_at_once(&mut more).await, "a third was held");
    }
    drop(slow);
    let no_hub = phone_path(&channel_of(&new_key()));
    let started = Instant::now();
    while status_or_closed(relay.addr, &no_hub).await != Some(101) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the places were not given back"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn behind_a_proxy_the_peer_has_no_handshake_cap() {
    let relay = by_header(Limits {
        handshakes_per_address: 2,
        ..roomy_limits()
    })
    .await;
    let mut slow = Vec::new();
    for _ in 0..2 {
        slow.push(TcpStream::connect(relay.addr).await.expect("connect"));
    }
    let mut third = TcpStream::connect(relay.addr).await.expect("connect");
    assert!(
        !closed_at_once(&mut third).await,
        "the proxy's third was refused"
    );
}

/// Writes the head of a masked client frame of `opcode` that says `length` bytes follow, and
/// none of them.
async fn announce_frame(ws: &mut Ws, opcode: u8, length: u16) {
    let MaybeTlsStream::Plain(stream) = ws.get_mut() else {
        panic!("a plain stream");
    };
    // FIN and the opcode; the mask bit and 0x7e, which says a 16-bit length follows.
    let mut head = vec![0x80 | opcode, 0x80 | 0x7e];
    head.extend_from_slice(&length.to_be_bytes());
    head.extend_from_slice(&[1, 2, 3, 4]);
    stream.write_all(&head).await.expect("write");
}

#[tokio::test]
async fn a_control_message_over_1_kib_is_refused_from_its_head_before_it_is_read() {
    let relay = start(roomy()).await;
    // Before registering: a text frame that says 60,000 bytes follow is closed at once, though
    // none of them came.
    let mut control = open(relay.addr, &hub_path(&channel_of(&new_key()))).await;
    challenge_of(&mut control).await;
    announce_frame(&mut control, 0x1, 60_000).await;
    assert_eq!(closed_with(&mut control).await, Some(1009));
    // Registered: a binary frame of 2,000 bytes is too big before it is the wrong type.
    let key = new_key();
    let mut control = register(relay.addr, &key).await;
    announce_frame(&mut control, 0x2, 2_000).await;
    assert_eq!(closed_with(&mut control).await, Some(1009));
}

#[tokio::test]
async fn a_signed_answer_replayed_on_a_new_connection_closes_4401() {
    let relay = start(roomy()).await;
    let key = new_key();
    let path = hub_path(&channel_of(&key));
    let mut first = open(relay.addr, &path).await;
    let challenge = challenge_of(&mut first).await;
    let signed_answer = answer(&key, &key, &signed(&challenge));
    first.send(signed_answer.clone()).await.unwrap();
    assert_eq!(next_json(&mut first).await, json!({"registered": true}));
    // The same answer on another connection, while the first is held and after it has gone.
    let mut replayed = open(relay.addr, &path).await;
    challenge_of(&mut replayed).await;
    replayed.send(signed_answer.clone()).await.unwrap();
    assert_eq!(closed_with(&mut replayed).await, Some(4401));
    first.close(None).await.unwrap();
    closed_with(&mut first).await;
    let mut replayed = open(relay.addr, &path).await;
    challenge_of(&mut replayed).await;
    replayed.send(signed_answer).await.unwrap();
    assert_eq!(closed_with(&mut replayed).await, Some(4401));
}

#[tokio::test]
async fn the_http_answers_head_405_426_and_400() {
    let relay = start(roomy()).await;
    let channel = channel_of(&new_key());
    let answer_to = async |request: String| http(relay.addr, &request).await;
    // HEAD /healthz: 200 with no body.
    let response = answer_to("HEAD /healthz HTTP/1.1\r\nHost: relay\r\n\r\n".to_owned()).await;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    assert!(response.ends_with("\r\n\r\n"), "{response}");
    // Another method: 405.
    for request in [
        "POST /healthz HTTP/1.1\r\nHost: relay\r\nContent-Length: 0\r\n\r\n".to_owned(),
        format!("POST /v1/phone/{channel} HTTP/1.1\r\nHost: relay\r\nContent-Length: 0\r\n\r\n"),
        format!("DELETE /v1/hub/{channel} HTTP/1.1\r\nHost: relay\r\n\r\n"),
    ] {
        let response = answer_to(request.clone()).await;
        assert!(
            response.starts_with("HTTP/1.1 405 "),
            "{request}: {response}"
        );
    }
    // A WebSocket path without a whole upgrade: 426.
    let upgrade = "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: \
                   dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n";
    for missing in [
        "Upgrade: websocket\r\n",
        "Connection: Upgrade\r\n",
        "Sec-WebSocket-Version: 13\r\n",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
    ] {
        let headers = upgrade.replace(missing, "");
        let request = format!("GET /v1/phone/{channel} HTTP/1.1\r\nHost: relay\r\n{headers}\r\n");
        let response = answer_to(request).await;
        assert!(
            response.starts_with("HTTP/1.1 426 "),
            "{missing}: {response}"
        );
    }
    // A head over 8 KiB, bytes after the head, a head that is not HTTP, and 65 headers: 400.
    // The long head is 8,193 bytes with no end, all of which the relay reads before it answers
    // (bytes left unread would reset the connection under the answer).
    let mut long = "GET /healthz HTTP/1.1\r\nHost: relay\r\nX-Pad: ".to_owned();
    long.push_str(&"x".repeat(8 * 1024 + 1 - long.len()));
    let many = (0..65).fold(String::new(), |mut many, n| {
        let _ = write!(many, "X-{n}: y\r\n");
        many
    });
    for request in [
        long,
        format!("GET /v1/phone/{channel} HTTP/1.1\r\nHost: relay\r\n{upgrade}\r\nearly"),
        "NOT HTTP AT ALL\r\n\r\n".to_owned(),
        format!("GET /healthz HTTP/1.1\r\n{many}\r\n"),
    ] {
        let response = answer_to(request.clone()).await;
        assert!(
            response.starts_with("HTTP/1.1 400 "),
            "{}: {response}",
            &request[..40]
        );
    }
}

/// A WebSocket upgrade request for `path` from `address` (by [`ADDRESS_HEADER`]), as raw bytes.
fn upgrade_request(path: &str, address: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: relay\r\n{ADDRESS_HEADER}: {address}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )
}

#[tokio::test]
async fn a_socket_over_its_address_cap_is_refused_429_before_the_upgrade_and_holds_nothing() {
    let relay = by_header(Limits {
        sockets: 3,
        sockets_per_address: 1,
        ..roomy_limits()
    })
    .await;
    let crowded = "198.51.100.1";
    let _held = try_control(relay.addr, &[(ADDRESS_HEADER, crowded)])
        .await
        .unwrap();
    // Refused connections that never read or answer anything are answered 429 and closed at
    // once, before any upgrade: none holds a descriptor or a buffer while a close waits.
    let path = hub_path(&channel_of(&new_key()));
    let mut silent = Vec::new();
    for _ in 0..3 {
        let mut stream = TcpStream::connect(relay.addr).await.expect("connect");
        stream
            .write_all(upgrade_request(&path, crowded).as_bytes())
            .await
            .expect("write");
        silent.push(stream);
    }
    for stream in &mut silent {
        let mut response = Vec::new();
        timeout(Duration::from_secs(1), stream.read_to_end(&mut response))
            .await
            .expect("closed at once")
            .expect("read");
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 429 "), "{response}");
    }
    // The relay-wide count is unchanged: two more sockets fill it, and one more is 503.
    let mut others = Vec::new();
    for address in ["198.51.100.2", "198.51.100.3"] {
        others.push(
            try_control(relay.addr, &[(ADDRESS_HEADER, address)])
                .await
                .unwrap(),
        );
    }
    let no_hub = phone_path(&channel_of(&new_key()));
    assert_eq!(
        status(relay.addr, &no_hub, &[(ADDRESS_HEADER, "198.51.100.4")]).await,
        503
    );
}
