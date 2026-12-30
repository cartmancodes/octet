# Octet for your phone

An Expo app (React Native, SDK 57) that lists the Octet sessions running on your Mac, shows each
transcript, sends prompts, answers approvals, changes mode and model, shows and commits what a
session changed, and starts or resumes a session. It talks to `octet hub` on your Mac through a
relay, end-to-end encrypted (Noise), with no VPN and no account; it holds no vendor credentials and
no SSH keys. Why the hub is built the way it is, and how to set up the Mac side, is in
[docs/remote-control.md](../../docs/remote-control.md#phone-app-hub). The relay is in
[docs/relay.md](../../docs/relay.md).

## What you need

- Octet on the Mac. `octet pair` starts the hub, if it is not running, and pairs the phone (see
  [Pairing](#pairing)).
- A relay both can reach. **The default relay is not deployed yet**, so until it is, run your own
  ([docs/relay.md](../../docs/relay.md)) and name it in `hub.json`, or a phone cannot reach the Mac.
- Node 22 and npm, to work on the app.

## Local development

```sh
cd apps/mobile
npm ci
npx expo start
```

Expo Go cannot run this app: it uses the camera, secure storage and biometrics through native
modules that need a build of its own (below). `npm start` serves the bundle to a development
build. Never pair a development build with the Mac you use every day: see
[Which build](#which-build).

| Script | What it does |
| --- | --- |
| `npm run typecheck` | `tsc --noEmit`, strict |
| `npm run lint` | `expo lint` over `app`, `src`, `modules` and `contract`; a warning fails it |
| `npm test` | Jest; hermetic (fake sockets, no network, no Mac); holds counts, sizes and identity, not wall-clock budgets. Every test runs as iOS, and the UI, hook and screen tests (`src/ui`, `src/hooks`, `src/screens`) run again as Android |
| `npm run perf` | The timed budgets (`*.timing.ts`), one at a time (see [Performance notes](#performance-notes)) |
| `npm run coverage` | `npm test` with a coverage summary; a report, not a gate |
| `npm run export:check` | Bundles for iOS and Android, which proves the app compiles with no missing native module |
| `npm run contract` | Runs the real `HubClient` against the real `octet hub` (see below) |
| `npm run swift:check` | Type-checks the Live Activity widget's Swift against the iOS simulator SDK, warnings as errors (see [Live Activity](#live-activity-dynamic-island)); skipped, and passing, where there is no Xcode, unless `SWIFT_CHECK_REQUIRED` is set: then it fails |

`make mobile-check` from the repository root installs the modules (`npm ci`), then runs typecheck,
lint, tests, the timed budgets and `swift:check`, as CI's `mobile` job does. That job runs on Linux,
which has no Xcode, so there `swift:check` skips. CI's `swift` job type-checks the Swift on macOS,
and fails if it finds no Xcode.

Tests follow one rule: a unit's test sits beside it with its name and case, plus an optional
concern (`Unit.concern.test.tsx`); a route's tests are `src/screens/<route>.<concern>.test.tsx`,
their first line naming the `app/` file; a flow across screens is in `src/flows/`. Setup that
several test files share is a rig in `src/testing/`, which the app never imports (lint refuses
it).

### The contract test

`npm run contract` (or `make mobile-contract`) starts `target/debug/octet-relay` on a free loopback
port and `target/debug/octet hub` dialling it (over `ws://`, which only debug builds allow), with
a fake session (a Unix socket, a registration and a journal in a temp directory). It pairs the way
the app does, with the owner's yes given on the hub's control socket as `octet pair` gives it, and
drives `HubClient` through the encrypted channel: hello, sessions, subscribe, replay, a live event, a prompt, an approval
answer, a dropped connection with a cursor (no duplicates), a ping, a desk command, the
workspace's changes, a diff of a listed file (and the refusal of one not listed), a commit and
then "Nothing to commit", notifications on (a push to a local fake, never to Expo, with the exact
content-free body), notifications off, and a revoke. The fake session's workspace is a git
repository the test makes in its temp directory, with its own `user.name`, `user.email` and
`commit.gpgsign=false` (the hub takes every `GIT_*` variable out of git's environment), so the
test needs `git` on the `PATH`. `npm run contract` builds nothing: run
`scripts/rust-env.sh cargo build -p octet -p octet-relay` first (`make mobile-contract` does). It
looks for them in `CARGO_TARGET_DIR` when that is set, and fails without them, never skips. The hub posts push with `curl`, so `curl` must be on the `PATH`. Its pushes name the hub's
channel id as `mac`. A second part runs two hubs at once on one relay, as two Macs (each with its
own temp directory and fake session, the same session id on both), feeds one store from both
clients and checks that both are listed apart, that an answer reaches only its own Mac's session,
and that the other Mac keeps streaming after one is unpaired. CI runs this test in its own
`contract` job.

## Building the app for a phone

The builds need your own accounts and tooling, and nothing here creates one. The repository
holds no EAS project id: `eas init` adds yours to `app.json` the first time you run it.
`eas.json` names three profiles: `preview`, `development` and `production`.

### Which build

**For daily use, on both phones, install the `preview` build.** It is a release build: it runs
only the JavaScript inside it, and it has no development launcher.

**Use `development` only while you work on the app, and never pair it with the Mac you use every
day.** If you did pair one, unpair it and revoke it on the Mac (`octet hub revoke NAME`).

A development build runs whatever JavaScript it is pointed at, and that code holds the pairing's
private key:

- With `expo-dev-client`, a tapped `exp+octet://` link can load a bundle from anywhere.
- A Debug build fetches its bundle from Metro over plain HTTP, so anyone on the same Wi-Fi can
  replace it.

Either way, that code can do everything the key allows, without Face ID: start a session in
full access, or allow an approval. Every check of the phone's own is in JavaScript, so none of them
stops it.

A development build says so: it shows an amber "Development build — don't pair with your everyday
Mac" on Pair, Sessions and Settings. It also keeps each pairing's key under its own keychain items
(`octet.token.dev.<id>`), so it never picks up the pairing of a release build on the same phone.
A development build also takes `ws://` pairing links, which only a debug hub makes; a release
build takes `wss://` only.

### iPhone

You need an Apple developer account: the paid program, which a device build requires.

```sh
npm install --global eas-cli
cd apps/mobile
eas login
eas init
eas device:create                                  # register the iPhone for internal builds
eas build --profile preview --platform ios
```

Install the build on your phone from the link EAS gives you.

To develop on the iPhone instead, run `eas build --profile development --platform ios`, then
`npx expo start`. The `development` profile needs `expo-dev-client`, which the project does not
include. `eas build` asks to install it, and whether to is up to you. It adds the dev menu and
launcher to that build.

### Android

An APK, built by EAS or locally.

```sh
cd apps/mobile
eas build --profile preview --platform android     # EAS: a release APK, and a link to it
npx expo run:android --variant release             # or locally: needs the Android SDK and a device
```

To develop instead, build with `eas build --profile development --platform android` or `npx expo
run:android`. The same rule applies: never pair that build with your everyday Mac.

## Pairing

1. On the Mac, run `octet pair` in a terminal. It starts the hub if it is not running (installing
   the per-user service, as `octet hub install` does), prints a QR code and a link, and waits. See
   [the guide](../../docs/remote-control.md#pair-a-phone-in-three-steps). (`/remote-control pair`
   in an Octet session shows the same code and asks the same question, once the hub is running.)
2. Open the app. Until it is paired it shows **Scan the code from octet pair**: point the
   camera at the code, inside the four corner brackets. Or tap **Enter code instead** and paste the
   link (`octet://pair/…`) into **Paste link** (with the camera off, those fields show at once).
   Once the link is valid the app asks `Pair with a new Mac?`, says `This adds a new Mac to this
   phone, reached through the relay <host>`, and the **Pair** button turns on (it is dimmed until
   then). It warns, in amber, when no paired Mac uses that relay (with none paired, when it is not
   Octet's default relay), when it is an IP address, and when it is a private or local name
   (`localhost`, `.local`, `.localdomain`, `.lan`, `.internal`, the reserved `.test` and `.example`, one
   word alone): **pair only if you just ran `octet
   pair` on your own Mac.** A link can come from anywhere, and the hub it names answers its own code
   check, so a stranger's link pairs the phone with a stranger's "Mac". Give the phone a name under **Device name** (the Mac lists it in `octet hub
   devices`; pairing again under a name the Mac already has replaces that phone) and tap **Pair**.
   Pairing a Mac this phone is paired with already first closes the phone's own link to it (the Mac
   shows offline meanwhile: its hub refuses a pairing under the name of a phone connected to it),
   and any background send to it under way (a Deny from the Island, a Live Activity's token, which
   then waits for the link), and sends the pairing once those closes are over, or after 3 seconds at
   most; no background send to that Mac is made until the pairing ends. If the pairing fails or is
   cancelled, that link connects again.
3. The app shows a six-digit code under **Check this code on your Mac**, and the Mac asks `Phone
   shows 482 913? Pair "<name>" (<platform>)? [y/N]`. If the digits match, answer `y` at the Mac. A
   toast then says `Paired with <the Mac>`. The link works once and expires after 10 minutes.

**If no code shows on the phone while the Mac asks, answer no.** The code comes from the hub, over
the encrypted channel, only to the phone it is holding for the Mac's owner. A Mac that asks while
your phone shows no code is holding someone else's phone (a copied link): answer `n` and run `octet
pair` again. The app waits 130 seconds for the answer; the Mac refuses after two minutes.

The app keeps each pairing's private key (the phone's own, made at pairing) in the iOS Keychain /
Android Keystore (`expo-secure-store`, readable while the phone is unlocked, this device only), never
in plain storage, together with the hub's public key (pinned at pairing), the Mac's channel id and
the relay address in its settings. A relay that changes means pairing again.

### More than one Mac

The app pairs with up to 4 Macs. To add one, open **Settings › Machines › + Pair another machine**
(off at 4: `4 Macs is the most`) and scan the code `octet pair` shows on that Mac. Every Mac stays connected while the app is
open; the Inbox and the drawer show all their sessions, each named by its Mac, and a Mac that can't
be reached shows "asleep" (back in the app, "connecting…" until its first try is over) and greys
only its own sessions. New session keeps the Mac you chose: if it drops while you type, its chip
says so and Start waits for it. In **Machines**, **Rename** gives a Mac a
name of 1 to 40 characters on this phone, and **Unpair** asks `Unpair <name>? Its sessions leave
this phone.` and drops only that Mac (a screen showing one of its sessions goes back to the Inbox).
A new Mac can carry any name, your own Mac's included: when one you pair has the name of a Mac
paired already, the app says `Two Macs are named <name>`, that the new one is a different Mac, and
which relay each is reached through, and offers **Remove the new Mac**. While two Macs share a name,
every place that names a Mac shows its relay with it (`Desk (relay.example.com)`); an Inbox card
short of room cuts such a label in the middle, so the relay stays in sight.

A push names the Mac it came from (`data.mac`, the hub's channel id: 64 lowercase hex digits), and a
tap opens that Mac's session. A channel id none of your pairings has, none at all, or a session that
has ended opens the Inbox (so does a notification left from before the relay, which named a host). A Mac you unpair while it can't be reached doesn't hear "notifications
off": it keeps pushing until you run `octet hub revoke <device>` on it, because the phone's push
token is shared with your other Macs (a tap on one finds no pairing for its channel id and opens the
Inbox). A pairing whose key the
phone can't read shows `offline` in Machines, and on Pair (with Unpair) when it is the only kind
left, so it can always be cleared.

## Screens

Every screen is drawn in the terminal's look: one monospace face, the TUI's colours, 1 px bordered
cards with their titles notched into the border, and touch targets of at least 44 pt. ☰ opens the
side drawer (or swipe in from the left edge) on the Inbox, a Conversation and Settings; opening it
puts the keyboard away.

Every screen follows the system's text size, up to the largest accessibility size: text wraps,
rows grow, and what sits side by side (two buttons, a key and its value) is stacked from 1.7 times
the default size. The glyphs in fixed chrome (the key bar, the Inbox's tabs, a header's glyph
buttons) stop growing at 1.6 times. The Conversation's Task strip stays one line while folded, at
every size, so the prompt line and the key bar keep their room; a tap on it unfolds it to show what
is happening now whole. A known limit: after the text size is changed while the app is open, text
that was cut stays cut until the app is reopened.

- **Pair.** A panel with the camera in four accent corner brackets and a bottom sheet: `PAIRED`
  (the Macs this phone is paired with, each with **Unpair** while none of them has a working
  pairing on this phone) and **Enter code instead**, which shows the paste and name fields. Opened
  from **+ Pair another machine**, it reads **Pair another machine**, with Cancel. A scanned code
  only fills the field; you confirm the Mac it names and tap **Pair**. After pairing, one offer to
  turn on notifications.
- **Inbox.** The live sessions in three tabs (Needs you, Running, Done). An approval is answered
  right on its card. **Allow all N once** first lists, in a sheet that scrolls, every request it
  will allow (its session and its command's first line that is not blank, or an edit's first file
  and how many more); **Allow N once** there (behind Face ID when
  that is on) answers the ones still open and still as listed. The sheet keeps the list it opened
  with: a request that arrives or changes while it is up is not added, is never sent by it, and is
  counted in one line (`1 more arrived or changed since this list opened …`); one that leaves drops
  out and the count follows. Closing and opening it again lists afresh. A request
  the Mac shortened, or one holding a hidden character (see the permission card), offers **Review**
  in place of Allow, and Allow all leaves it out. The Inbox and the Allow all sheet judge a request
  by the summary they show: a hidden character that is only in the full request (a written file's
  content, say) holds it for Review on the session's card, not in the Inbox.
- **New session / Resume.** Tap the chips for the Mac, folder, engine and model, and mode, write
  the prompt and start; or resume a recent session. The folder chip offers the folders of the
  Mac's sessions and recent sessions, and those in its `hub.json` `workspaces`. The model chip
  starts at the engine's own default and goes through the models the Mac has for that engine: its
  last list of them, and those a running session lists. No session of the engine need be running
  or open on the phone. (A Mac with an older Octet sends only the models of the sessions opened
  on the phone.) A change of engine takes it back to the default. The conversation opens at
  once, and the first prompt goes once the agent has connected (until then its Task line says
  `Connecting — your prompt goes next`). A session that stops first, or does not connect within
  60 s, gets the text back in its prompt, with a note. The 60 s count only while the phone is
  linked to the Mac: time in the background or offline is not counted, and the Mac's next list
  decides.
- **Conversation.** The transcript, the model and mode menu, the permission card, the prompt line
  with its slash menu, and a key bar for the terminal's keys. The permission card draws every
  character of what Allow runs: a control character, a line or paragraph separator, a default
  ignorable one or a format character (an escape, a tab, a zero-width space, a bidi mark, a variation
  selector, a Hangul filler, a tag character, an interlinear annotation mark) shows as its code, `\u{1b}`, the same list the desk draws so, and a real
  newline as a line break. Text the hub sends already drawn so passes through as it is. A request holding one says `Hidden characters` and is allowed (by
  **Allow** or the key bar's **y**) only once **Show full request** has been opened. Words in the prompt that were not
  sent (a draft) are there again after you leave the conversation or close the app, and go when
  they are sent or the session ends. Drafts stay on the phone (app storage, at most 16 sessions),
  are never logged or sent by the app, and go with their Mac when you unpair it; on Android the
  system's device backup, where it is on, can include the app's storage and with it the drafts.
- **Changes.** What the session's workspace changed since the last commit, opened from **view ›**
  beside a tool entry that edited a file, or **Changes ›** in Usage or Session info. Each file shows
  its status, `+added −removed` and a bar, and a tap opens its diff; **Checks** shows the last test
  command with ✓ or ✗, and **Branch** the branch and how far ahead it is. Pull down to ask again
  (while the Mac can't be reached, a pull does nothing).
  - **Commit** opens a sheet with the message, prefilled with the session's first prompt as one
    line of at most 72 characters, cut at the last whole word; edit it (up to 2,000 characters) and tap **Commit**. Face ID is
    asked every time, whatever **Face ID to allow** says, and a failed or cancelled check sends
    nothing. The Mac commits everything in the workspace (`git add -A`, then `git commit`), and
    its hooks run. A toast says `Committed <hash> on <branch>`, and the list refreshes. A refusal
    (a turn running, a merge under way, nothing to commit, a hook that failed) shows the Mac's
    words in the sheet and keeps the message; the words go when **Commit** goes off for another
    reason. If the answer is lost, the sheet says so and the list is asked for again, which shows
    whether it committed. **Commit** is off while the Mac can't be reached or an approval waits.
  - **Open PR on the desk** shows `gh pr create` to run at the Mac, and sends nothing. The phone
    can't push, open a pull request or commit only some files.
- **Settings.** Five cards: **Machines**, **Notify me when**, **Live Activity** (only on an iPhone
  that has Live Activities), **Face ID to allow** and **Encryption speed**. **Machines**: each Mac with ● or ○, its own state (`online`,
  `connecting…`, `asleep` or `offline`), its relay address, **Rename** and **Unpair**; this phone's name; and
  **+ Pair another machine**. **Notify me when**: three switches, **An action needs approval**, **A turn
  finishes** and **A session hits an error**, one per kind of push. A switch moves only when the
  Mac acknowledges (a refusal or an unreachable Mac is said below them). Turning one on while
  notifications are off asks the phone's permission and turns on approvals and errors with it;
  turning the last one off turns notifications off. A phone paired now starts with approvals and
  errors on and finished turns off; an app updated from before the switches, with notifications
  on, shows all three on, which is what the Mac was sending it.
  **Face ID to allow**: turns the Face ID check on allowing an approval on or off (turning it off
  asks for Face ID; full access always asks). **Live Activity** (only on an iPhone that has Live
  Activities: iOS 17.2 or later): on by default; see [Live Activity](#live-activity-dynamic-island).
  **Encryption speed**: **Measure** times this phone's encryption, in every build, and shows the
  mean handshake time and the rate. The footer names the app version.
- **Toasts.** One line at the top of a screen, under its header (over the drawer too). When an
  approval newly arrives for a session other than the one you are in (its Conversation, Changes
  or Usage), and you are not on the Inbox, `<name> needs approval` appears with **View**, which
  opens it.
- **Links.** A well-formed pairing link (`octet://pair/…`) opens Pair with the link filled in; the
  Live Activity's links are under [Live Activity](#live-activity-dynamic-island). Any other link the
  system opens into the app (a pairing link that is not one, a path, a query, malformed
  percent-encoding) opens the Inbox, or Pair on a phone with no Mac, before the router reads it: the
  router's query parser can hang on malformed percent-encoding.

## Notifications

The app can notify you when an agent needs approval, hits an error, or finishes a turn, while the
app is closed.
The Mac's hub sends the pushes through Expo's push service, only to a phone that has no open
connection to it, and shows nothing while the app is open. Push tokens belong to an EAS project, so
notifications need the app's **EAS project id**: it is not in this repository (it is yours). `eas
init` (see [Building the app for a phone](#building-the-app-for-a-phone)) writes it to `app.json`
as `extra.eas.projectId`; build again after that. Without it the **Notify me when** switches in
Settings are off and say so, and pairing skips the notifications step. On iOS, EAS also sets up the
Apple push credentials for the build; on Android, push needs a Firebase (FCM) credential added to
the EAS project. Neither is in this repository.

Set it up with your own accounts (nothing here creates one):

1. `eas init` in `apps/mobile`, if you have not (it adds the project id to `app.json`).
2. iPhone: register the iPhone with EAS before the first build (`eas device:create`), then run
   `eas build --profile preview --platform ios`. When the build asks "Setup Push Notifications
   for your project" / "Generate a new Apple Push Notifications service key", answer yes. The manual
   route is `eas credentials`. This needs the paid Apple developer account that the device build
   already needs.
3. Android, in three parts:
   - In the Firebase console, create a project and add the Android app (the package name in
     `app.json`), then download `google-services.json`. Put it at the root of `apps/mobile` and add
     `"googleServicesFile": "./google-services.json"` under `expo.android` in `app.json` yourself
     (this repository does not add it: a missing file would break prebuild and export). It holds
     only public identifiers, so it may be committed.
   - In the Firebase console go to Project settings, Service accounts, "Generate new private key".
     This FCM V1 service-account key is a secret: **never commit it** (add it to `.gitignore`).
   - Upload it: `eas credentials`, then Android, the build profile (`preview`),
     Google Service Account, "Manage your Google Service Account Key for Push Notifications (FCM
     V1)", "Set up a Google Service Account Key for Push Notifications (FCM V1)", "Upload a new
     service account key". The same page is on expo.dev under Credentials, Service credentials.
4. Build again (`eas build --profile preview --platform ios` or `android`) and install it.

Turn it on in the step after pairing or in **Settings**: the app asks the phone for permission,
then registers its token with the Mac. Turning it off, or unpairing, tells the Mac to stop; an
unpair the Mac doesn't hear (it is out of reach) drops the phone's push registration instead, so
the Mac's next push bounces and it forgets the token. Taking the permission away in the phone's
settings also tells the Mac to stop, on the next connection; give it back and the app registers
again. Tapping a notification opens that session, and opening the app clears its notifications
from the tray. A push says only `Octet` and one of `Approval waiting`, `Session error` or `Turn
finished`. On Android each goes to its own channel (**Approvals**, **Session errors**, **Finished
turns**), which the phone's settings can silence one by one; approvals and errors sound, finished
turns don't. What the hub sends, where, and when is in [the guide](../../docs/remote-control.md#push-notifications).

## Live Activity (Dynamic Island)

On iOS 17.2 and later a Live Activity shows, in the Dynamic Island and on the Lock Screen, whether a
session is running, waiting for approval or done, with the time since; the expanded view names the
waiting approval's session and command, with **Deny** and **Allow**. The app itself runs on iOS 16.4
and later; below 17.2 (and on Android, and in Expo Go) there is no Live Activity, and **Settings**
shows no switch for it.

- **One activity, two drivers.** While the app is open (on any screen) the app drives the activity:
  it starts it while a session runs or an approval waits, changes it at most once a second, and ends
  it 5 minutes after every session went idle. It reads what to show from the same lists as the
  Inbox, with the hub's rules (one scenario fixture, `crates/octet-hub/tests/data/activity-scenarios.json`,
  is run by both sides' tests), so the activity looks the same whoever drives it. An activity that is
  already there (the hub started it while you were away) is taken over as soon as ActivityKit hands
  its token to the app, even with every session idle: it is updated, and ended 5 minutes after they
  went idle as the app saw it. An app opened with every session idle already can't tell from the
  Mac's list when they went idle, so it counts from its first list: the activity then ends 5
  minutes after the app opened, not 5 minutes after the sessions went idle. When a new activity appears, the native module ends the ones it saw before it, so they
  don't stack; one it already saw, or one already over, ends nothing, so one activity always stays.
- **While it isn't**, one Mac's hub starts, updates and ends that same activity through APNs, with
  content-free pushes (the state, the hub's own session id, its channel id, two times and a count; no
  names or commands), each start and update stale 15 minutes on: the widget then dims it and shows a
  muted **Stale**. It updates it through the activity
  token the phone registered, so only once that token has reached the hub. That needs your APNs key
  in the hub's `hub.json`: the setup, and exactly what is sent, are in [the
  guide](../../docs/remote-control.md#live-activity-dynamic-island). Coming back to the app ends
  nothing: the app takes the activity over.
- **One Mac drives the Island.** The phone gives its ActivityKit tokens to one Mac at a time: the
  Mac of the lead session while the app is in front (else the one it chose before, which it
  remembers, else the first paired Mac). Every other Mac is told `clear_activity`, so two hubs never
  fight over one activity. The choice moves only while the app is in front. While you are away the
  Island follows that Mac; the other Macs still send their push notifications. A Mac out of reach
  when the choice moves away from it is told on its next connection, and again each time you come
  back to the app.
- **Tokens.** The app gives the driving Mac its ActivityKit tokens (`register_activity`) over its
  own connection, when they change, and when it is out of reach, on its next connection. Each is 1
  to 1024 lowercase hex digits (Apple doesn't fix the length; iOS 26.5 issues 256), on both sides. A
  registration or `clear_activity` the Mac turns away for now (busy, rate-limited, not saved, timed
  out) is tried once more 5 seconds later. The hub counts a token's 12 hours from its first
  registration, so the app registering it again at each launch doesn't stretch them. A token per
  activity is kept, so one activity's end never takes back another's token. A new activity token
  that comes while the app is in the background (an activity the hub just started) is handed over at
  once, over a short background connection to that Mac (its hello says `background: true`, so the
  hub doesn't take it for the app in front), which registers and closes on the answer or after 10
  seconds; a closed app that iOS launches in the background for the token hands it over once it has
  read its settings and pairings. This needs iOS to give the app time in the background when the
  token arrives, and the phone unlocked: each Mac's private key is in the keychain readable only
  while unlocked (`WHEN_UNLOCKED_THIS_DEVICE_ONLY`).
- **What a locked phone costs.** Without the hand-over (a locked phone, or no background time), the
  Mac never gets the token of the activity it started: it can neither update nor end it until you
  unlock and open the app. That activity keeps what it started with, shows as stale (dimmed, marked
  **Stale**) 15 minutes on, and the Mac starts no second one for up to 8 hours while it waits for
  the token. Opening the app takes it over and brings it up to date; opened with no activity left to
  take over (you dismissed it), the Mac's hold ends at once, and the next approval while you are
  away starts one again. Unpairing a Mac stops any background send to it, then
  tells it `clear_activity` as well as "notifications off".
- **The names and commands** the widget shows come from the phone only: the app writes each waiting
  approval's session name (at most 80 characters) and command (folded and drawn like the Permission
  card, hidden characters as their code, at most 200) to the App Group `group.dev.octet.mobile`, at most 64 of them, newest first, whenever the
  approvals change, keyed by the Mac's channel id and the session. Both are marked
  privacy-sensitive, so iOS hides them on a locked phone when set to. Unpairing a Mac removes its
  entries.
- **Deny** answers no to that approval, on the Mac that owns it, without Face ID (it allows
  nothing). With the app in front it goes over that Mac's connection; in the background, at once over
  a short background connection to that Mac (closed on the answer or after 10 seconds). The button
  waits, at most 9 seconds, for the app's word that the send is done (`denied.<uuid>` in the App
  Group), and the module holds iOS background time from the tap until JavaScript says so
  (`denySettled`, at most 10 seconds); a token handed over in the background is held the same way
  (`handOverSettled`). On a locked
  phone that connection can't be made, so the Deny waits for you to unlock and open the app. One that
  couldn't go is sent on the Mac's next connection, within 10 minutes. Each Deny is sent once.
- **Allow** opens `octet://approve/<channel id>/<session>/<approval>`. The app opens that approval's
  session, where Allow asks for Face ID (if **Face ID to allow** is on) and waits out the 400 ms arm,
  as anywhere else: the link alone never allows. It opens the session only while the approval is
  the session's front one, the one its Permission card shows. A malformed link, one for a Mac that
  isn't paired, a session that ended, an approval already answered or one waiting behind another
  opens the Inbox and sends nothing. It is judged by the Mac's first list after the app comes back
  (or the link is up again), never the one held from before; the Inbox shows while it waits, up to
  8 seconds, then stays.
- **Two alerts for one approval** that starts the activity while you are away: the push notification
  and the activity's start alert (Apple requires one to start an activity by push).
- **Turning it off** in **Settings › Live Activity** ends the activity, tells every Mac to forget
  this phone's tokens (`clear_activity`) and empties the App Group. Turning it on registers again.
  The app asks the phone again at each foreground whether Live Activities are on for it: turned off
  in the phone's settings, it acts as the switch off (and hides it); turned back on, it registers
  again, and the switch in Settings comes and goes with it. A dismissed activity is not started
  again by opening the app, only by a change. One that lands while the switch is off is ended.
- **What is checked, and what still needs a phone.** The module (`modules/octet-live/ios`) and the
  widget (`targets/octet-live`) share one file of constants, `OctetLiveShared.swift`, kept twice as
  the same bytes. Checked automatically:
  - `npm test`: `native.contract.test.ts` holds the cross-file contracts (the two copies equal, each
    shared constant equal to the TypeScript one, the attributes type and its fields, the kinds and
    their poses, the App Group, the entitlements, the iOS floors, `STALE_AFTER` against the hub's);
    `native.source.test.ts` pins the Swift's statements, and is expected to change with the Swift.
  - `npm run swift:check`, which `make mobile-check` runs too: type-checks against the iOS
    simulator SDK, with every warning an error, the widget's Swift (`targets/octet-live`, `_shared`
    included) at the widget's 17.2 floor, and what the app compiles too at the app's 16.4 floor:
    the `_shared` files and `OctetActivityAttributes.swift`, whose copy in the module is the same
    bytes. It needs Xcode (it uses
    `/Applications/Xcode.app` when the selected developer directory has no iOS SDK); without one
    it prints `swift:check skipped: no Xcode` and passes, so on Linux, CI's `mobile` job included,
    it checks nothing. CI's `swift` job runs it on macOS with `SWIFT_CHECK_REQUIRED` set, so there
    it fails if it finds no Xcode.

  `swift:check` does not cover the module's Swift (`modules/octet-live/ios`): it imports
  `ExpoModulesCore`, so only an app build compiles it. Run `npx expo prebuild --platform ios` in a
  scratch copy of this folder, `pod install`, then build the `Octet` scheme for the iOS simulator.
  Nothing automatic builds it. Only a phone shows whether the activity starts, updates, dims, ends
  and answers Deny: the device pass below.

## Device pass

The tests cannot cover a real phone. Run this on the iPhone 15 and on the Gemini 10 with a `preview`
build from your own EAS project, against real Claude and Codex with tiny prompts in a throwaway
workspace. Tick each one on each phone.

- [ ] Pair the phone (QR code, and the pasted link), on cellular, through the hosted relay once it is
      deployed. The phone and the Mac show the same six digits. A second phone that uses the same link
      gets no code and is refused.
- [ ] Notifications on, then a push on a locked phone: start a turn that needs approval, lock the
      phone, and the push arrives reading `Octet` / `Approval waiting`.
- [ ] Tap that push: the app opens on that session (from locked, from the background, and from a
      closed app).
- [ ] Allow behind biometrics: the approval needs Face ID or the fingerprint, and the turn goes on.
- [ ] With **A turn finishes** on, a finished turn on a locked phone pushes `Turn finished`; with
      the app open, nothing does. With it off, nothing is pushed for it.
- [ ] A session error on a locked phone (an `error` record in its journal: a turn that fails) pushes
      `Session error`, on the iPhone and on Android (where it arrives on the **Session errors**
      channel, with sound). With **A session hits an error** off, nothing is pushed for it.
- [ ] Each switch in **Notify me when** moves only after the Mac acknowledges, and survives a
      restart of the app.
- [ ] An approval that arrives with the app open, still waiting when you leave the app: one push.
- [ ] With `octet hub install`, after a fresh login and no tmux running, start a Claude session
      from the phone.
- [ ] **Deny** from the Island against its 10 seconds on cellular through the relay, cold and warm,
      locked and unlocked: the whole trip (name lookup, TLS, the WebSocket, the relay's splice, the
      handshake, `hello` and the ack) finishes in time, or the app opens for the answer.
- [ ] Time the crypto on each phone (a long journal replay, and the handshake), the Android phone
      being the likely worst case.
- [ ] Switch from Wi-Fi to cellular mid-turn: the transcript resumes with nothing missing or doubled.
- [ ] Answer an approval on one phone: it closes on the other phone and on the desk.
- [ ] Change the model and the mode; full access asks for the typed confirmation.
- [ ] Resume a recent session and start a new one, then join it from the desk with `tmux attach`.
- [ ] Return to the app after a long background: it reconnects at once, without a pull to refresh.
- [ ] All three switches off in Settings: no more pushes. Revoke the phone on the Mac
      (`octet hub revoke`): the app says it is unpaired.
- [ ] Pair a second Mac from **+ Pair another machine**: both Macs' sessions show in the Inbox,
      each named. A push from each Mac, tapped, opens that Mac's session.
- [ ] Rename a Mac; unpair it while its conversation is open: the app goes back to the Inbox and
      the other Mac keeps working.
- [ ] Live Activity (iPhone, iOS 17.2 or later): `npx expo prebuild` and the device build succeed
      with the widget target (the Swift has been built only for the simulator). On iOS 16.4–17.1 the
      app installs and runs with no Live Activity and no switch.
- [ ] With the app open, start a turn: the Island shows the coding mascot and the time; an approval
      shows the approval pose, the session's name and its command; the activity ends 5 minutes after
      every session is idle.
- [ ] With your APNs key in `hub.json` (`sandbox` matching the build), lock the phone and start a
      turn that needs approval: the activity starts by push (with its alert, and the push
      notification beside it), and nothing in it names the session beyond what the App Group holds.
- [ ] **Deny** on the Island, with the app in the background and the phone unlocked: the approval
      is denied on the desk within seconds, the app never opened. With the phone locked: the Deny
      goes once you unlock and open the app. **Allow**: the app opens on that session, asks for Face
      ID, and allows only after it.
- [ ] Background hand-over, with the phone **unlocked**: with the app in the background, and again
      with it closed (swiped away), and the activity started by push, check in `hub-audit.jsonl`
      that an `activity registered` line follows the start within seconds (iOS gave the app
      background time for the token), and that the activity then updates as the session changes.
      With the phone **locked** expect no such line: the keychain can't be read while locked, so
      the Mac can neither update nor end that activity; it shows as stale (dimmed, marked **Stale**)
      15 minutes on, no second one starts, and opening the app takes it over. If no line comes even
      unlocked, iOS gave no background time.
- [ ] Two Macs, one idle, the phone away for more than 5 minutes while the other runs a turn: the
      activity is not ended, and follows the busy Mac (the lead's when you left). The idle Mac's
      `hub-audit.jsonl` shows `activity cleared` for this phone.
- [ ] The app open on the **Inbox** when an approval arrives: exactly one activity, and no
      push-start alert. A push-started activity while the app was away, then the app started one:
      only one stays.
- [ ] Open a session while the hub's activity shows: the same activity goes on, now driven by the
      app (no second activity, no blink). Unpair the Mac: no activity starts again from it.
- [ ] Turn **Settings › Live Activity** off: the activity ends and no push starts one again; on
      again: the next approval while away starts it.

## Performance notes

- Every list over a few items is a FlashList (v2, which measures rows itself: no
  `estimatedItemSize`). The Inbox, the drawer, Recent and Changes use `keyExtractor`, and
  `extraData` for what changes how their rows draw. The transcript adds `getItemType` (one type per entry kind, so
  recycled rows are like for like), `maintainVisibleContentPosition={{ startRenderingFromBottom:
  true }}` (it opens at the end and keeps its place when rows change), and `scrollEventThrottle`
  32 for the follow-the-output logic.
- The Inbox and the drawer turn off FlashList 2's default of keeping the first visible row in place
  (`maintainVisibleContentPosition={{ disabled: true }}`): they are drawn from their top, so a card
  that arrives is never scrolled out of sight above the list, and one that leaves leaves no gap.
- A list's pull to refresh is never taken away while it is shown: on iOS that changes the scroll
  view's children, which remounts the rows, and FlashList's scroll anchor then draws them about a
  million points down. Changes keeps its pull while the Mac can't be reached, and the pull does
  nothing then.
- Rows (`TranscriptRow`, `InboxCard`, the drawer's rows, `RecentRow`) are `React.memo` with stable
  callbacks and no inline object or function props. An Inbox card draws again only when what it
  shows changed (`sameItem`).
- The saved settings are read from storage once, and held: every screen draws them from that copy
  (`useSettings`), and a write that goes through updates it (`src/persist.ts`).
- A reply is Markdown, whether it is streaming or done. A streaming reply keeps the blocks before
  its last whole one and parses only what came since, so a chunk costs the same however long the
  reply is. Within a long paragraph, the spans of a start that nothing after it can change are
  kept, and only the rest is parsed again. The newest blocks of a streaming reply are drawn in
  pieces of 1 to 2 K characters (a paragraph or quote cut after a line break, else after a space;
  a code block likewise), so a chunk lays out and draws its last piece, not a whole block of up
  to 80 KB; once the reply is done each block is one text again (a code block copies whole). A finished reply is parsed once per text, in a cache of at most 2 MB that unpairing
  clears.
- A reply draws its newest 400 blocks, under "N earlier blocks of this reply are on the Mac".
  The phone keeps the last 64 KiB of a reply; N counts the blocks it let go of too (not those of
  the start of one text record longer than 256 K characters, which is never scanned).
- A tool call costs a fixed 256 bytes toward the memory limits, even when its strings are empty.
  A tools entry holds 500 calls, then "N more calls on the Mac". An end finds its call by id.
- Each Mac's client hands its frames on as they come (`batchMs: 0`; a client alone batches every
  50 ms), and every Mac's frames go into one store commit at most every 50 ms, so a frame waits
  for that one window only; an approval being raised does not wait for it, and commits at once
  (at most once per 50 ms). The store applies them in one `set`, and every part a batch did
  not change keeps its identity, so a screen that selects narrowly does not draw for another
  session's output.
- Each Mac's sessions list is whole, at most 200 rows in 96 KiB, at most four a second (see [what
  the phone is sent](../../docs/remote-control.md#what-the-phone-is-sent)). The store cleans only
  the last list of a Mac's batch, and a row the hub left a field out of keeps the approval's gist
  it had while the count says it still waits.
- A transcript keeps its newest 1,000 entries, in at most 4 MiB; over the oldest one kept it says
  "N earlier entries of this session are on the Mac".
- The phone keeps the transcripts of the 4 sessions you looked at last. Opening another one
  replays it from the Mac.
- The timed budgets are held by `npm run perf`, which runs the `*.timing.ts` files one at a time so
  that one budget's work cannot slow another's clock. The counts, sizes and identity of what the
  work keeps are held by `npm test`. Budgets leave room for a busy machine:
  - `src/perf.timing.ts`:
    - 20,000 text and 2,000 tool events through the reducer and store in under 1 s;
    - a hostile turn of 20,000 empty tool calls in under 600 ms;
    - a turn of 5,000 Read calls in under 100 ms;
    - a turn of 60,000 text and call pairs in under 1 s, no batch over 50 ms.
  - `src/perf.render.timing.tsx`:
    - 10 chunks into a streaming reply of 16,000 paragraphs in under 500 ms;
    - a finished reply of 16,000 code fences in under 1 s.
  - `src/markdown/blocks.timing.ts`, `src/markdown/parse.timing.ts` and
    `src/model/transcript.timing.ts`: a streamed chunk costs the same however long the reply is,
    pathological Markdown parses in linear time, and 20,000 tool calls or mixed events apply in
    a second or two.
- Counts that tests hold:
  - `src/perf.test.ts`:
    - 20,000 text and 2,000 tool events leave a transcript with the prompts, calls and the last
      reply, and another session's view untouched;
    - a hostile turn of 20,000 empty tool calls stays in bounded memory, with every call
      counted;
    - a turn of 5,000 Read calls and one of 60,000 text and call pairs stay inside their limits.
  - `src/perf.render.test.tsx`:
    - 100 streamed text events draw a session's transcript at most once per batch plus two, and
      never another session's transcript or a card;
    - a streaming reply of 16,000 paragraphs and a finished one of 16,000 code fences each draw
      fewer than 1,000 text nodes.
  - `src/perf.scale.test.tsx`, at several Macs' scale: 4 Macs of 200 sessions each, each sending
    three lists every 50 ms, with the whole shell up (the Inbox, the drawer open, the Live Activity
    controller and the toasts):
    - each store commit in under 50 ms on average (about 4 ms alone);
    - at most one commit per 50 ms, and one list cleaned per Mac per commit;
    - the Inbox's cards drawn only when what they show changed, and its lists made once a commit;
    - no toast, no App Group write, and the Island changed at most once a second.

## Troubleshooting

**The Inbox shows "Can't reach your Mac".** The phone reached the relay, but the relay has no hub
for that Mac (a close of 4404), or it could not reach the relay at all. Check, on the Mac, that the
hub is running (`/remote-control` reports `Hub: running` and `Relay: has the hub`) and that the
phone has a network. A hub dials the relay only while a phone is paired or a pairing is open, so a
Mac whose last phone was revoked stays "Can't reach your Mac" for ever: remove it in **Settings ›
Machines › Unpair**. If you changed the relay in `hub.json`, or the default relay moved, the phone
must pair again. While the default relay is not deployed, a phone cannot reach any Mac that has not
named a relay of its own.

**The app is back on the pairing screen ("Scan the code from octet pair"), saying "This phone was unpaired on the Mac".** The Mac
removed this phone (`octet hub revoke NAME`), so the hub no longer knows its key. Pair again with
`octet pair`. `octet hub devices` lists the phones the Mac knows.

**Allow says "Face ID isn't set up on this phone. Turn it off in Settings to allow from here."**
Allowing an approval asks the phone's biometrics first. If Face ID or a fingerprint isn't set up on
the phone (or none is enrolled), the app can't ask and sends nothing. Enrol one in the phone's own
settings, or turn off **Face ID to allow** in the app's Settings (☰, then Settings).
Deny never needs it.

**A session I started doesn't appear.** Phone-started sessions run in tmux on the Mac. Check
`tmux ls` for an `octet-...` session (`tmux attach -t octet-NAME` shows what it says): tmux must
be installed, the workspace must be one the hub allows (a folder from your recent sessions, or in
`hub.json`'s `workspaces`), and at most eight phone-started sessions run at once. Pull down on the
Inbox to refresh it; after a Start the app says "NAME hasn't appeared yet. Check tmux on the Mac." when the session is late.

**Pairing says the link is invalid, expired or already used.** A link works once and lasts 10
minutes. Run `octet pair` again for a new one. A Mac with no phone paired leaves the relay when its
link runs out, so there an aged link says `This link has expired, or your Mac is offline`: the
relay finds no Mac on the link's channel, which is also what a Mac that is asleep or off gives,
and the phone can't tell the two apart. If the app says `Pairing was refused on the Mac`, the
owner answered no, or two minutes passed with no answer.

**The Mac asks to pair but the phone shows no code.** Answer no at the Mac and run `octet pair`
again: the Mac is holding someone else's phone, not yours (see [Pairing](#pairing)).

**The camera is off.** The pairing screen says "Camera access is off — paste the link instead": paste the
link into **Paste link** (the fields show at once).
