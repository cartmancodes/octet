# Running the relay

The relay is how a phone reaches its Mac. The hub on the Mac dials out to it and registers its
channel; a phone dials the same relay; the relay splices the two WebSockets together and passes
binary messages between them unchanged. The hub and the phone run Noise end to end over those
messages, so the relay never holds a key and never sees a frame's contents. The design is
`docs/superpowers/specs/2026-11-19-relay-connectivity-design.md` (sections 4, 9 and 10); the code
is `crates/octet-relay`.

It is one small container: a single Rust binary, `octet-relay`, behind the hosting platform's
TLS proxy. It needs no database and no disk.

## What the relay sees

A relay, honest or not, sees each connection's address (or the proxy's), the channel ids hubs
register and phones ask for, connection ids, and the timing and size of every message. It can
drop, delay or cut a connection. It cannot read or change a frame (authenticated encryption),
pose as a hub (it lacks the identity key the phone pinned) or as a phone (it lacks a phone's
key), keep a departed phone looking present, or see a pairing link: those travel by QR code.

It logs counts and errors only: never a channel id, a connection id or a client address. Every
five minutes, and when it stops, it writes one line with the sockets and channels open against
their ceilings and what happened since the last line (registrations, phones, splices, refusals by
kind). The proxy in front is another matter: see [The proxy](#the-proxy).

## Exactly one instance

The channel table is in memory. Run **exactly one** instance, on a platform that allows
long-lived WebSockets and does not autoscale it. Two at once would split hubs from their
phones: a phone that lands on the instance its hub did not register with is told there is no
hub.

A deploy must **stop the old instance before it starts the new one** (on most platforms a
"recreate" or "stop first" strategy, not a rolling or blue-green one). What users see: every
connection drops when the old instance stops, and every hub and phone reconnects by itself on
the reconnect schedule (half a second, doubling to 30 seconds, with jitter). Nobody re-pairs, and
phones resume from their cursors. If the relay is down, no phone can connect; the desk is
unaffected.

## The proxy

The relay serves plain HTTP and WebSockets on `PORT` (8080 by default) on every interface, and
expects the platform's proxy to terminate TLS for it. `OCTET_RELAY_HOST` names the one address to
listen on instead: `127.0.0.1` for a relay behind a proxy on the same machine, so the port is
reachable only through it. It must be an IP address; anything else stops the relay at start-up. In a
container leave it unset, or the published port cannot reach the relay. Set up the proxy so that:

- **It does not log request paths.** Paths hold channel ids (`/v1/hub/<channel>`,
  `/v1/phone/<channel>`). Turn the proxy's request logging off, or strip the path from it.
- **Its idle timeout is above 60 seconds.** The relay pings every connection every 20 seconds,
  which keeps an idle splice open through any proxy whose timeout is longer than that; give it
  room (60 seconds or more).
- **It passes WebSocket upgrades** on `/v1/…`, and lets `GET /healthz` through for health checks.
- **It tells the relay the client's address** in a header. Set
  `OCTET_RELAY_CLIENT_ADDRESS_HEADER` to that header's name (for example `Fly-Client-IP`, which
  the platform's proxy sets on its own, or `X-Forwarded-For`). The per-address limits count by
  it. Unset, the relay counts by the socket's peer address, which behind a proxy is the proxy's,
  so every client would share one allowance. How the relay reads the header:
  - **The last address of the last line.** Of several lines with that name the relay takes the
    last, and of several comma-separated addresses in it the last. A proxy *appends* the
    address it saw to `X-Forwarded-For`, after whatever the client wrote there, so the last
    address is the proxy's and a client cannot choose it. A proxy that adds a header line of its
    own must add it after any line the client sent, or replace them. The last line is the last
    whatever its bytes: one that is not text counts as the peer (below), never as an earlier
    line the client wrote.
  - **Only an address counts.** The value must be an IP address, or one with a port
    (`198.51.100.7`, `198.51.100.7:4433`, `[2001:db8::7]:443`). Anything else (`unknown`, a
    name, an address with a zone id such as `fe80::1%en0`), an empty last item, and a request
    that lacks the header are all counted under the socket's peer address: behind a proxy, the
    proxy's own. So a proxy that leaves the header off some requests, or passes the client's
    own text through, puts those clients into one shared allowance; none of them can pick an
    allowance of its own.
  - **One proxy hop.** With two proxies in front (a CDN before the platform's proxy), the last
    address is the one the inner proxy saw: the CDN's edge, which every client behind that edge
    shares, so they are throttled together. Use a header the outer proxy sets on its own (a CDN's
    client-address header) and have the inner proxy pass it unchanged.

With the header set, the relay does not cap connections still sending their request per peer,
because every peer is the proxy: **the proxy must absorb slow requests**, opening its connection
to the relay only once it holds a whole request head (most do), so that one client sending
slowly cannot take the relay's 2,000 places for connections still sending their request.

Once the header is set, **the relay's port must be reachable only through the proxy**: anyone
who can reach the port directly can write the header and pick the address they are counted
under. Do not publish the container's port to the internet beside the proxy.

## Running it

Build the image from the repository root, tagged with the commit it was built from. The two
base images are pinned by digest in `Dockerfile.relay` (the tag each digest was read for is in a
comment beside it), and `.dockerignore` sends the builder only the workspace manifests and
`crates/`:

```sh
docker build -f Dockerfile.relay -t octet-relay:$(git rev-parse --short HEAD) .
```

Run it:

```sh
docker run -d --name octet-relay --restart unless-stopped -p 127.0.0.1:8080:8080 \
  --ulimit nofile=65536:65536 --memory 4g \
  -e OCTET_RELAY_CLIENT_ADDRESS_HEADER=X-Forwarded-For octet-relay:<tag>
```

The image runs the one binary as a non-root user (uid 10001). `PORT` changes the port inside the
container (and `OCTET_RELAY_HOST` the address, which in a container stays unset: see
[The proxy](#the-proxy)). The binary stops on `SIGTERM`, which drops every connection.

Check it from a machine outside the platform:

```sh
docker run --rm octet-relay:<tag> probe wss://relay.example.com
```

`octet-relay probe <url>` registers a throwaway channel under a fresh key, connects a phone
socket to it, opens the hub's data connection for that phone and passes a message each way. It
prints `ok` and exits 0, or prints which step failed and why and exits 1. `ws://host:port` works
for a relay without TLS (a local one, say).

## Pointing a hub at it

The hub uses the default relay unless `hub.json` (in the hub's data directory, beside
`devices.json`) names another:

```json
{
  "relay": "wss://relay.example.com"
}
```

It must be `wss://<host>` or `wss://<host>:<port>`, with no path. Phones keep the relay they
paired through: phones paired before the change must pair again, and `octet pair` says so.

## What to watch

- **The process is up**: the platform's health check on `GET /healthz` (`200 ok`). It shows the
  process answers, nothing more.
- **The probe**: `octet-relay probe wss://<host>` after every deploy, and on a schedule (every
  few minutes) from somewhere outside the platform, alerting when it exits non-zero.
- **Sockets against the ceiling**: the five-minute log line reads `sockets N of 20000, handshakes N
  of 2000, channels N of 5000`. Near the ceiling, new connections are refused (503 before the
  upgrade, 4429 after it) while established ones carry on; one address over its own caps is refused
  too (429 before the upgrade, 4429 after it). A climbing `dropped at the handshake ceiling` count
  means many connections that open and send their request slowly or never: a flood, not phones.
  Connections dropped at accept because one peer address (or its /48) holds all its places count
  under `refused by a limit`, not on that line.
- **Open files**: an `accept failed: Too many open files` line means the open-file limit is
  below what the ceilings need (see [Limits](#limits)).
- **Egress**: the platform's bandwidth graph. Each connection is read at up to 256 KiB a second
  after a 4 MiB burst, so a sustained climb means many busy phones, or someone using the relay as
  a pipe.

## Limits

The defaults (`crates/octet-relay/src/limits.rs`): messages up to 66,560 bytes, and up to 1 KiB on a
hub's control connection (a longer one is refused from its frame's head, before it is read); 16
phone sockets per channel, waiting and spliced alike; 5,000 channels and 20,000 sockets across the
relay; 2,000 connections still sending their request (one more is closed as it is accepted, unread),
and, when no client-address header is set, 32 of them from one peer address (an IPv6 address counts
by its /64) and 256 from one IPv6 /48, so one subscriber with a /56 cannot take them all; 30 phone
connections and 10 registration attempts a minute per client address (an IPv6 address counts by its
/64); what one client address holds at once: 8 registered channels and 64 open sockets (control,
phone and data alike) for an IPv4 address or an IPv6 /64, and 64 channels and 1,024 sockets for an
IPv6 /48 as a whole; of one channel's 16 places, at most 2 still waiting for their hub per client
address (places already spliced do not count); 256 KiB a second per connection after a 4 MiB burst,
every message counting (control messages, pings and pongs too); 10 seconds for a phone's hub to
connect, for a hub to answer its challenge, and for a client to send its request; a ping every 20
seconds, and a connection that leaves two unanswered is dropped. Over a limit the newcomer is
refused; an established splice is never dropped for one.

**What one address holds.** A channel counts against the address its registration came from for as
long as the registration lasts, and a socket against the address that opened it for as long as it is
open; both come back the moment it ends, however it ends. There is no idle expiry: a hub may wait
days for a phone. A socket past its address's cap is answered 429 before the upgrade, so it is never
upgraded and holds nothing; a registration past it is closed with 4429. Both count as refused by a
limit. The caps are what keeps one actor from filling the relay-wide ceilings: at the defaults,
filling the 5,000 channels takes 625 IPv4 addresses (or 79 IPv6 /48s), and filling the 20,000
sockets 313 (or 20 /48s).

The trade-off is people behind one address. Carrier-grade NAT on mobile networks, and offices, put
many users behind one IPv4 address, and they share its allowance: 64 sockets is about three Macs
with 16 phones each, or some 60 phones at once, and 8 registered hubs. Past that, the next one is
refused (429, or 4429 for a registration) and retries on its reconnect schedule. A hub refused so
logs `Couldn't register with the relay: the relay's limit of connections from one network address
was reached …; trying again later`, and `octet pair` says the relay refused the hub for that limit,
rather than that it can't reach the relay. Of one channel's places, one address may hold only 2 that
still wait for the hub's data connection: three phones of one household that connect in the same
instant (the hub splices in milliseconds) see the third retry.

**Someone who knows a channel id** (a revoked phone, anyone who saw the pairing QR code) can still
keep that channel's phones out by holding its 16 places, coming back as each one ends. A place the
hub has spliced is held until the hub drops a phone that never says hello (10 seconds), and the
per-minute connect rate (30) bounds those to about 5 per address. A place the hub has not spliced
(it ignores connects past its own rate) waits up to 10 seconds, and the cap bounds those to 2 per
address. Here an address is an IPv4 address or an IPv6 /64, so holding all 16 takes 4 of them at the
least and 8 once the hub stops splicing (4 either way before the cap). One IPv6 subscriber is often
given a /56, which is 256 /64s: enough on its own, so for such a person the cap changes nothing. It
raises the number of IPv4 addresses needed; it does not end the problem. The lasting fix is a
per-device ticket the hub hands out and checks before the relay gives a phone a place: a protocol
change, left for the owner.

If real users meet the caps, raise them in `crates/octet-relay/src/limits.rs`, knowing that each
raise lowers the number of addresses it takes to fill the relay.

Memory is what bounds a relay at its ceilings. Each socket keeps an 8 KiB read buffer, which grows
only for a message longer than that, and keeps the room it grew for its largest message: an idle
socket costs about 18 KiB, about 100 KiB more after a 40 KiB message, and about 160 KiB more
after a 64 KiB one (measured on macOS; a second message of the same size adds nothing). Each
spliced phone holds two sockets. Anyone may send one 64 KiB message through each socket they
hold, so **size for the worst case: about 180 KiB a socket**. At the default 20,000 sockets that
is about 3.4 GiB; give the container at least 4 GiB, or lower `sockets` in
`crates/octet-relay/src/limits.rs` (a rebuild) to the memory you have divided by 180 KiB, less
headroom. A relay sized below that is killed by the platform when memory runs out, which drops
every splice at once. (One client address holds at most 64 sockets, about 11 MiB, so filling the
relay takes hundreds of addresses; see above.)

**Open files.** Each socket, and each connection still sending its request, is one open file:
at the default ceilings the relay needs about 22,000 (20,000 sockets and 2,000 requests) and a
few more. Many container runtimes start a process with a soft limit of 1,024, under which new
connections fail at accept long before the ceilings, and the log fills with `accept failed: Too
many open files`. At start-up the relay raises its soft limit to the hard limit and logs the
result (`octet-relay: open files N`; a limit below what the ceilings need adds a `warning` line),
so it is the hard limit that must be high enough. Run the container with a limit above that
(`--ulimit nofile=65536:65536` with `docker run`, or the platform's setting), and check the
platform's real limit after a deploy.

## Updating and rolling back

Images are tagged with the commit they were built from; never deploy `latest`. To update, build
and push the new tag, then deploy it with the stop-first strategy and run the probe. To roll
back, deploy the previous tag the same way: the relay keeps no state, so any tag can follow any
other.

## Deploy checklist

1. Build the image at the commit to deploy: `docker build -f Dockerfile.relay -t
   octet-relay:<commit> .`, and push it to the platform's registry.
2. Confirm the service runs exactly one instance with autoscaling off, and deploys stop the old
   instance before starting the new.
3. Confirm the proxy terminates TLS, passes WebSocket upgrades, has an idle timeout of 60 seconds
   or more, and does not log request paths.
4. Confirm `OCTET_RELAY_CLIENT_ADDRESS_HEADER` names the header the proxy writes the client's
   address to (as the last address of its last line), that only one proxy sits in front or the
   header is the outer one's, and that the relay's port is reachable only through the proxy.
5. Confirm the health check is `GET /healthz`, the container has at least 4 GiB of memory (or
   `sockets` was lowered to fit; see [Limits](#limits)), and its open-file limit is above 22,000
   (`--ulimit nofile=65536:65536` or the platform's setting).
6. Deploy the tag. Expect every hub and phone to drop and come back within half a minute.
7. Run `octet-relay probe wss://<host>` from outside the platform; it must print `ok`.
8. Open the app on a phone (on cellular) and check its Mac shows as connected.
9. Note the deployed tag, and the one before it to roll back to.
10. Make sure the scheduled outside probe is still running and alerting.
