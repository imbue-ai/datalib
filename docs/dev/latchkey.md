# latchkey: how Datalib signs in

Every source that reaches a web service signs in through
[latchkey](https://github.com/imbue-ai/latchkey), a command-line tool
that keeps credentials encrypted on the machine and puts them on
requests for us. A downloader never sees a token: it runs
`latchkey curl <url>`, and latchkey adds the header or cookie that
service needs. This page is what you need to know before touching a
sign-in, the wizard's account row, or a provider's HTTP client.

## How Datalib runs it

- **One pinned version.** `LATCHKEY_VERSION` in
  `datalib/backend/runtime/src/node_runtime.rs` names it, and the
  bundled runtime ships that version beside its own Node. Nothing runs
  whatever `latchkey` happens to be on the PATH.
- **Requests** go through `datalib_etl_web::http::latchkey_curl`, which
  sets `LATCHKEY_CURL` on the `latchkey` it starts to our router curl, so
  that Cloudflare-fronted hosts get the Chrome-impersonating curl
  ([`curl_impersonate.md`](curl_impersonate.md)). It also points that
  `latchkey`'s `CURL_HOME` at a directory holding an empty `.curlrc`, so
  the curl it runs reads no `~/.curlrc`, and passes `--globoff`, so a
  URL holding `[…]` or `{…}` is the one request latchkey checked.
- **The wizard** runs the other commands (`services info`,
  `auth browser`, `auth set`, `ensure-browser`, and for Google
  `auth browser-prepare` and `auth prepare`) from
  `datalib/backend/http/src/connect.rs`, and checks a connection by
  running `datalib-step probe`, which makes one real request.
- **`--account` is a global option**, so it goes *before* the
  subcommand: `latchkey --account work curl …`, never after.
- **One store, `~/.latchkey`**, shared by every library and by the
  `latchkey` command a person runs. The exception is a protected
  library in the desktop app: its server starts with
  `LATCHKEY_DIRECTORY` naming a store inside the library, which starts
  empty, and `LATCHKEY_KEYRING_SERVICE_NAME` naming a keychain item of
  that library's own. Every latchkey it runs inherits both
  (`datalib/tauri/README.md`, "A protected library"). **That keychain
  item protects nothing by itself:** any program running as you can get
  the key by running the app's Node. Only the protected folder keeps the
  sign-ins from it.
- **Its usage count is off.** Left alone, latchkey pings
  `latchkey.goatcounter.com` once a day from any run, and the README says a
  sync sends no telemetry. `latchkey_command` and the wrapper we ship both set
  `LATCHKEY_DISABLE_COUNTING=1`; `latchkey_counting_test` runs the pinned
  package to show that it holds.
- **Node starts with `--disable-sigusr1`**, from `bundled_command` and
  from the `latchkey` wrapper we ship (`scripts/latchkey-wrapper.sh`).
  Without it, any program running as the same user can send Node the
  `SIGUSR1` signal, which opens Node's debugger, and read a running
  latchkey's decrypted sign-ins out of its memory
  ([#1515](https://github.com/imbue-ai/datalib/issues/1515)).
  `//datalib/backend/runtime:debug_signal_test` signals the pinned Node
  to check.

## Every run reads the keychain

latchkey keeps its encryption key in the system keychain, and every
invocation reads it, even `--version`, unless `LATCHKEY_ENCRYPTION_KEY`
or `LATCHKEY_GATEWAY` is set. On a Mac the first read can put up a
password prompt. So the wizard runs latchkey only after a person picks
a source that needs it, never on page load. A protected library's item
puts up no prompt: the app's Node made it, so the Node is on its list.

The log says what a prompt would otherwise leave no trace of. At launch
the server writes one line, "where this library's latchkey keeps its
sign-ins and finds their key", with `store`, `keychain_item`,
`key_in_environment`, `gateway` and `protected_library`; it never holds
the key. A wizard lookup that takes five seconds or more writes "latchkey
was slow to answer about a service", with `service` and `ms`. Both are
`info` lines, so the log card shows them. A log cannot record a dialog
itself, so a slow answer may also be a service validating a credential.

Tests always set a key of
their own (below). The container has no keychain and keeps the key in
its bind mount instead ([`docker.md`](docker.md)).

## Three kinds of service

A latchkey *service* is a name (`slack`, `google-gmail`, `claude-ai`)
plus the URLs its credential is good for and how to get one.

| kind | examples | where it comes from |
|---|---|---|
| **built-in** | `slack`, `discord`, `google-gmail`, `google-calendar`, `google-chat`, `google-people`, `github`, `fastmail`, `fastmail-dav`, `linear`, `notion`, `todoist` | ships inside latchkey |
| **plugin** | `garmin` | a package under `<latchkey dir>/plugins/<name>/`. Datalib vendors the ones it needs (`third-party/latchkey-garmin/`) and installs them on the first sign-in (`http/src/plugins.rs`); a copy without Datalib's stamp is the person's own and is never touched. |
| **registered** | `claude-ai`, `chatgpt`, `babyconnect` | `latchkey services register`, run by the wizard on the first sign-in from the catalog entry's `credentialRegister`. latchkey refuses to re-register a name it already holds, so a registration someone made by hand stays theirs. |

`latchkey services info <name>` reports a plugin as `built-in` and a
registered service as `user-registered`. When two services cover the
same URL, `latchkey curl` uses the first one that holds a credential,
so a stale sibling can shadow the service you just signed in to.

## An OAuth client of your own

Google's services (`google-gmail`, `google-calendar`, `google-people`,
`google-chat`, `google-drive`, `google-docs`, `google-sheets`,
`google-slides`) sign in through an OAuth client in a Google Cloud project, and latchkey ships none. Until
a service has one, `auth browser` refuses at once with "requires
preparation first", which the wizard reads as
`IssueKind::NoOauthClient`. latchkey keeps one client per service,
apart from its accounts; every account of the service shares it. Two
commands store one:

- **`auth browser-prepare <service>`** drives the Cloud console in the
  browser: it makes or reuses a project named `Latchkey-<service>`
  (`Latchkey-gmail`), turns on that service's APIs, sets up the consent
  screen and creates a Desktop app client. It takes minutes, and needs
  2-Step Verification on the Google account. So each service gets a
  project of its own, and Google limits how many an account may have.
- **`auth prepare <service> '{"clientId":…,"clientSecret":…}'`**
  stores a client made some other way, with no browser. Nothing ties a
  client to one service, so a single client whose project has every
  API turned on can be given to all of them.

Each service is still its own sign-in, because latchkey asks for each
one's scopes separately; only the client is shared.

Once a sign-in has reported the refusal, the wizard offers both:
"Create one for me" sends `create_oauth_client` with the next
`POST /api/latchkey/<service>/connect`, which runs `browser-prepare`
before the login; a pasted client goes to
`POST /api/latchkey/<service>/oauth_client`, which turns Google
Cloud's downloaded `client_secret.json` into latchkey's shape
(`http/src/oauth_client.rs`), runs `auth prepare`, and the wizard then
signs in. latchkey cannot say whether a service has a client short of
trying, which is why the offer comes after the refusal.

### A source that signs in to several services

Google Drive's download reaches `google-drive`, `google-docs`,
`google-sheets` and `google-slides`, and needs the same account on
each. Its catalog entry names the first as `credentialService` and the
rest as `credentialAlso`, and the wizard's one "Sign in with browser"
runs `auth browser` for each in turn. Every one of them names its own
accounts, so the first login says who, and each later one is passed
`--account` only where that service already holds the account; a login
that lands on someone else stops the run. A service that already holds
the account is skipped, so a run cut short is finished by the logins
left ("Finish signing in as …"), and when all of them hold it every one
is run again. The decision is `datalib/ui/src/config/multiSignIn.ts`.
Such a source is offered only the pasted client, stored on every
service with one `POST …/oauth_client` each: `browser-prepare` would
make a Cloud project per service. It has no "Paste a key" tab, since a
pasted key would reach only the first service.

## Read-only sign-ins

Datalib only reads, so a browser login asks a Google service for a
read-only scope rather than latchkey's default, which can write:
`latchkey auth browser <service> --scopes <scope>`. The table is
`LOGIN_SCOPES` in `datalib/backend/runtime/src/latchkey_login.rs`, and
the wizard's sign-in and every printed "log in with …" hint build the
command from it.

| service | scope asked for | latchkey's default |
|---|---|---|
| `google-drive`, `google-docs`, `google-sheets`, `google-slides` | `drive.readonly` | `drive` and `drive.file`; for the other three, the product's read-write scope and `drive.readonly` |
| `google-gmail` | `gmail.readonly` | `gmail.modify`, `gmail.settings.basic` |
| `google-calendar` | `calendar.readonly` | `calendar`, `calendar.events` |
| `google-people` | `contacts.readonly` | `contacts` |
| `google-chat` | `chat.spaces.readonly`, `chat.messages.readonly`, `chat.memberships.readonly`, `chat.messages.reactions.readonly` | the same four without `.readonly`, and `chat.users.readstate` |

The Drive source's four services all get `drive.readonly`: the Docs,
Sheets and Slides APIs answer every read the download makes with it, and
`google-docs` also carries Drive's file URLs. That was measured on a real
Workspace account: every read answered `200`, and a write was refused
with `403 ACCESS_TOKEN_SCOPE_INSUFFICIENT`. Google's consent screen
also lists `userinfo.email` and `userinfo.profile`, which latchkey adds
to every Google sign-in to learn which account signed in; both only
read. `google-drive.spec.ts` in the e2e_auth suite checks the scopes the
consent screen is sent.

latchkey refuses `--scopes` naming a scope it does not offer the
service, before a browser opens. `latchkey services info <service>`
lists the ones it offers under `capabilities.scopes`, and
`//datalib/backend/runtime:latchkey_pinned_test` checks the table
against the pinned latchkey. Each stored credential records the scopes
it was granted, which `services info` shows beside its account.

A credential stored before Datalib asked for read-only scopes keeps the
scopes it was granted until someone signs in to that service again.

A sign-in replaces whatever that service and account held. In the
shared `~/.latchkey` that includes a read-write credential another tool
stored for the same Google account; a protected library's store is its
own, so a sign-in there replaces nothing outside it.

## Accounts: who names them

latchkey can hold several credentials for one service, one per
*account*. An account is a free-text name, spaces and all. The empty
name is the default account, which is where a credential goes when
nobody names one. A source picks its account with
`latchkey_settings.account` in its config, which becomes `--account` on
every request. Leaving the setting out passes no flag at all, so Datalib
never sends `--account ""`.

**Who picks the name depends on the service**, and only for a browser
login. `latchkey services info` says which, as
`capabilities.detectsLoginAccount`:

| | browser login (`auth browser`) | pasted credential (`auth set`, `auth set-nocurl`) |
|---|---|---|
| **detects the login account** (Slack, Discord, Gmail, Fastmail, GitHub, Garmin, Linear, Todoist) | The service names the account: the login asks who you signed in as (an email, a workspace user) and stores the credential under that. `--account X` is accepted only when X is already stored, which refreshes it. A new name is refused before any browser opens. | Stored under the name you give. |
| **does not** (every registered service, so Claude and ChatGPT; `openrouter`, `ngrok`) | You name it: `--account X` stores under X, a new name included. With none, the default account. | Stored under the name you give. |

The flag describes a browser login, so it means nothing for a service
that has none: latchkey reports `true` for `fastmail-dav` and `notion`,
which only take a pasted key. `e2e_auth/accounts.spec.ts` checks the
rule against the pinned latchkey for every service the catalog signs in
to with a browser.

When no account is named, latchkey works it out from what is stored:

- **nothing stored:** the default account;
- **one account stored:** that one, named or not. A read uses it, and a
  `set` without `--account` *overwrites* it;
- **two or more:** it refuses and asks for `--account` ("Multiple
  accounts are stored…").

Three more rules follow from that:

- **A name is overwritten without asking.** Two credentials that must
  live side by side on one service need two names, as
  [Fastmail's](#fastmail) contacts and calendar passwords do.
- **A paste with no name overwrites a lone named credential**, a browser
  login say. So the wizard's paste form always stores under a name, and
  `pasteTarget` in `datalib/ui/src/config/credentialShape.ts` says what
  that name will replace.
- **`--account` naming nothing stored fails before anything is sent**,
  so it never shows up as a 401.

### What the wizard does with this

The account row has one account box per source, and it behaves
the way the service names accounts (`ServiceInfo.account_naming`, read
off `detectsLoginAccount` and whether the service has a browser login):

- **The service names it** (Slack, Gmail, Garmin, …): the box says so
  and offers the accounts latchkey holds. "Sign in with browser" passes
  `--account` only when the box names one of those, and then reads
  "Sign in again as …"; otherwise it adds an account and the box takes
  the name latchkey reports. A new name typed in the box is kept only
  for a pasted key, which latchkey stores under the name it is given,
  and the sign-in tab says the login will replace it. The pure decision
  is `datalib/ui/src/config/accountNaming.ts`.
- **You name it** (Claude, ChatGPT, and every service with no browser
  login, such as `fastmail-dav`, `notion` and `gitlab`, where a pasted
  key is the only way in): the box takes any name, a new one included,
  and every way of signing in stores under it. Empty means the default
  account. Its help line is `NAME_IT_HELP` in the same file.

## Fastmail

Three sources read from Fastmail, over three hosts and two built-in
services:

| source | protocol | host | service | read-only credential |
|---|---|---|---|---|
| `email` (`jmap`) | JMAP | `api.fastmail.com` | `fastmail` | an API token |
| `calendar` | CalDAV | `caldav.fastmail.com` | `fastmail-dav` | an app password for "Calendars (CalDAV)" |
| `contacts` | CardDAV | `carddav.fastmail.com` | `fastmail-dav` | an app password for "Contacts (CardDAV)" |

All three are made in Fastmail under Settings → Privacy & Security, each
with a **Read-only access** box. The combined "DAV" app password has no
such box. Measured against a live account:

- **No one credential reaches everything.** An API token gets 401 from
  both DAV hosts. The contacts password gets 401 from the CalDAV host,
  and the calendar password from the CardDAV host.
- **Fastmail enforces read-only itself**: a read-only app password's
  `DELETE` gets 405, and a read-only token's write fails with
  `accountReadOnly`.
- **A browser login (`auth browser fastmail`) is never read-only**, since
  Fastmail offers no such scope, and serves mail alone: latchkey files it
  under `fastmail`, which does not cover the DAV hosts.

**The two app passwords need two account names**, since they are on one
service. The wizard suggests them (`credentialPaste.accountSuffix` in
`datalib/ui/src/config/catalog.ts`); from a terminal:

```sh
latchkey --account "you@fastmail.com contacts" auth set fastmail-dav -u "you@fastmail.com:$(pbpaste)"
latchkey --account "you@fastmail.com calendar" auth set fastmail-dav -u "you@fastmail.com:$(pbpaste)"
```

**"The … server refused the credential latchkey sent"** means every
discovery URL answered 401 or 403. Likeliest first: an API token pasted
where an app password belongs, an app password for the other protocol, a
revoked one, or a lapsed subscription, under which Fastmail refuses every
app password while JMAP keeps working.

**A calendar password the wizard marks expired may be fine.** latchkey
checks every `fastmail-dav` credential against the CardDAV host, where a
calendar-only password gets 401
([imbue-ai/latchkey#167](https://github.com/imbue-ai/latchkey/issues/167)).
Ask with **Check connection** instead, or by hand, where 207 means it
reads:

```sh
latchkey --account "you@fastmail.com calendar" curl -sS -o /dev/null -w '%{http_code}\n' \
  -X PROPFIND -H 'Depth: 0' https://caldav.fastmail.com/dav/
```

How Fastmail's DAV servers answer is in the calendar provider's
[`INGEST.md`](../../datalib/backend/etl/providers/calendar/INGEST.md#fastmail-caldav--measured-against-a-live-account).

## It speaks HTTP and nothing else

latchkey only ever puts a credential on an HTTP request it makes
itself; it never hands the credential out. A protocol curl cannot hold
a session for (IMAP, say) cannot go through it, and Datalib does not
pull secrets out of latchkey to get around that.
The email source's
[`DOWNLOAD_MODES.md`](../../datalib/backend/etl/providers/email/DOWNLOAD_MODES.md#5-why-there-is-no-imap-mode)
says why.

## A gateway holds everything elsewhere

Under Minds, Datalib runs with `LATCHKEY_GATEWAY` set, and latchkey
forwards `services info`, `auth browser` (its `--scopes` included) and
`curl` to a latchkey running elsewhere. It refuses every command that changes local state:
`ensure-browser`, `services register`, `auth set` and `auth clear`.
The wizard therefore offers no sign-in of its own there and says where
to sign in instead, and no plugin is installed.

Whether a forwarded `auth browser` works is up to the gateway, so
nothing Datalib says may assume either way. What is printed at run time
checks: a step's hint and a provider's error
(`datalib_etl_web::latchkey::sign_in_advice`) read `LATCHKEY_GATEWAY`
and give the advice for whichever case applies.
What is written down once for everyone says both: a source's help page
and its page in `docs/user/sources/` give the local commands and what to do
instead with that variable set, and a stanza's comment, which ends up in
someone's config with no room for that, names no command at all.

## The browser

`auth browser` needs a browser configured. The wizard first runs
`ensure-browser --source
existing-config,system-browser,existing-playwright-browser`, which looks
only for a browser already on the machine. If none turns up, it downloads Playwright's Chromium, once, and says
so on screen while it runs.

latchkey keeps **one saved browser session** (`browser_state.json.enc`)
for every service and account, and a login starts from it, so a site
you signed in to before opens already signed in. That saves a password,
and latchkey takes the session's cookie from the browser when the site
sends no new one. But it is signed in as whoever used it last, and a
service that does not detect the login account files that person under
the name it was given. So the wizard starts the login from a signed-out
browser (`LATCHKEY_EPHEMERAL_BROWSER`, which neither loads nor saves
the session) when the service does not detect the account and latchkey
already holds a different account for it: a second Claude or ChatGPT
account. The decision is `freshBrowser` in
`datalib/ui/src/config/accountNaming.ts`.

## Starting over

To test a sign-in from scratch, clear every credential and the saved
browser session at once:

```sh
npx -y latchkey@<LATCHKEY_VERSION> auth clear -y
```

With no service name it deletes `credentials.json.enc` and
`browser_state.json.enc` from latchkey's directory (`~/.latchkey`
unless `LATCHKEY_DIRECTORY` says otherwise). Every data root on the
machine shares that directory, and under Minds the gateway's store is
the host's, so this signs out everywhere. The one exception is the
desktop app's protected libraries, which each have a store of their own
(`datalib/tauri/README.md`, "A protected library"). To clear one, point
`LATCHKEY_DIRECTORY` at its `system/latchkey` and
`LATCHKEY_KEYRING_SERVICE_NAME` at its keychain item; macOS first asks
whether your terminal may open the protected folder, unless the terminal
has Full Disk Access. Latchkey's browser keeps no
profile of its own, so the cookies go with that file. It leaves
`config.json` (the browser path and the services the wizard
registered), `plugins/` and the keychain key; to test those first-run
steps too, move the whole directory aside instead.

## Signing in again without a person

A token-capture service (ChatGPT) stores a token the page mints from
its session, and that token expires; latchkey has no refresh for it.
But `auth browser` starts from the saved browser session, so while
that session is still signed in the login finishes in about ten
seconds with nobody at the keyboard. A download can therefore renew
its own credential on a `401` with
`datalib_etl_web::latchkey::renew_by_browser_login`, which runs it
under a time limit and refuses under a gateway or in playback. The
saved session belongs to whoever used it last, so a provider that
renews must check the account it got before using it
(`chatgpt/src/ingest/api.rs`).

## When it fails

- `latchkey curl` exits 1 when latchkey will not send the request at
  all: no credential, a missing plugin, a refresh that failed, a
  keychain prompt nobody answered, a gateway that did not answer. Every
  later request would fail the same way, so a provider ends the run on
  it rather than retry. The exit alone cannot say whether signing in
  again would help, so a provider asks `HttpError::what_failed`
  (`datalib/backend/etl/web/src/http.rs`), which reads what latchkey
  printed: `Credential` is a sign-in to ask for; `Latchkey` is anything
  else that stops every request, shown as latchkey wrote it with no
  sign-in advice.
- When latchkey's permissions refuse a request, a local latchkey exits
  126 and a gateway answers 403 with `"latchkeyError": true`. The HTTP
  layer turns both into `HttpError::NotPermitted` before a provider
  reads the status, so no provider mistakes it for the service turning
  the credential away. Signing in again cannot fix it; granting the
  permission can. Behind a gateway (`LATCHKEY_GATEWAY` set), a step's
  sign-in hint points at the gateway instead of `latchkey auth browser`,
  which the gateway refuses.
- A request that gets no answer within its timeout fails as
  `HttpError::Timeout`, and leaves nothing running. The HTTP layer
  SIGKILLs latchkey when it stops waiting, and also passes curl
  `--max-time` with the same timeout: latchkey starts curl as a child
  that a kill of latchkey does not reach, so curl ends by itself
  instead of holding the connection until the server answers. Both are in the step's process group,
  so a step the runner stops takes them with it.
- **latchkey's own message is shown and logged as it printed it.**
  Every error latchkey prints is one of its typed messages, and none
  repeats a header or token it was handed; curl runs with `-sS` and
  prints only its own one-line errors. The URL beside it is a
  `ShownUrl` (`datalib/backend/etl/web/src/http.rs`): scheme, host and
  path, never the query, where a signed link carries its signature, nor
  the signed end of a YoLink path.
- The wizard turns what a sign-in or a probe ran into into one
  sentence per kind of trouble: `IssueKind` in
  `datalib/backend/probe/src/issue.rs`, worded in
  `datalib/ui/src/config/issues.ts`.

## Credentials stay off command lines

A command line is readable by every program on the machine (`ps`), so a
credential on one is a credential handed out.

**A request's credential is not on curl's command line.** latchkey
writes the arguments it starts curl with (the `Authorization` header, a
cookie, a user and password, and the caller's own) into a curl config
file, and runs curl as `[-q] --config /dev/fd/3`. The file is deleted
before it is written, so it has no name and reaches curl only as an
inherited descriptor. `//datalib/backend/runtime:latchkey_pinned_test`
checks this against the pinned latchkey. Where the system has no
`/dev/fd` (Windows, a Linux without `/proc`), latchkey puts the
arguments on the command line instead.

So anything that stands in for curl has to read that file: the router
(v0.8.0 and later, [`curl_impersonate.md`](curl_impersonate.md)), the
fake services' `curl_shim.sh`, and the `e2e_auth` suite's script. One
that reads only its command line finds no URL and no header there.

**A pasted credential is on `latchkey`'s own command line** for the
second the command runs. The wizard's paste form stores one with
`latchkey auth set <service> -H '<header>'` (or `-u user:password`, or
`auth set-nocurl <service> <folder>`), and a pasted OAuth client with
`latchkey auth prepare <service> '<json with the secret>'`, and the
pinned latchkey takes all of these only as arguments. It is the same
exposure as the `auth set … $(pbpaste)` a person would type, and the
wizard cannot close it from its side. What would close it, upstream:

- `auth set <service> --stdin`, reading the curl arguments from stdin,
  one per line (a header line stays one argument, spaces and all);
- `auth set-nocurl <service> --stdin`, the same for a plugin's
  arguments;
- `auth prepare <service> -` reading the JSON from stdin.

latchkey already reads a secret from stdin once, for `re-encrypt`'s new
key. Once a pinned latchkey has these, `connect.rs` writes the secret
to the child's stdin and nothing else changes.

## What latchkey is handed of the server's environment

Every child Datalib starts is handed only the variables it is listed
for (`datalib_env::inherit_only`). latchkey, from the wizard, gets what
any program needs (`HOME`, `PATH`, `TMPDIR`, the locale, proxy and
certificate settings), every `LATCHKEY_*` variable, and what its
browser and keyring need on Linux (`DISPLAY`, `WAYLAND_DISPLAY`,
`XAUTHORITY`, `DBUS_SESSION_BUS_ADDRESS`, `PLAYWRIGHT_BROWSERS_PATH`). A
step gets the same, since it may run `latchkey curl`; an applet gets no
`LATCHKEY_*` at all, so a package's applet never sees the store's key.

## Testing against the real thing

A provider's `live` tests reach the real service with your own
credentials, and need `LATCHKEY_CURL` pointed at the router curl
([`testing.md`](testing.md)).

`//datalib/ui:e2e_auth` runs the wizard's sign-ins against the real
pinned latchkey, a fake internet and a headless browser, with a store
and key of its own, so it never reads the keychain.
[`datalib/ui/tests/e2e_auth/README.md`](../../datalib/ui/tests/e2e_auth/README.md)
says what stands in for what. To try latchkey by hand without touching
your own store:

```sh
export LATCHKEY_DIRECTORY=$(mktemp -d) LATCHKEY_ENCRYPTION_KEY=$(openssl rand -base64 32)
npx -y latchkey@<LATCHKEY_VERSION> services info slack
```
