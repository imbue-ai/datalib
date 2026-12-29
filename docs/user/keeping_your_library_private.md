# Keeping your library private

Datalib keeps two things worth stealing: your mirror, which is
everything it has downloaded, and your sign-ins, which let it download
more. This page says who on your own computer can reach each one, what
the desktop app's protected and encrypted libraries change on macOS,
and what each of the dialogs they bring up means. The
[first-time user guide](first_time_user.md) sends you here from its
step 2.

## Who can use your sign-ins, and why

Every program you start on your computer runs *as you*, and macOS and
Linux mostly treat all of them alike: what one of them can read, the
others can too. That covers both halves of what Datalib keeps:

- **Your mirror** is ordinary files in your data root. Any program
  running as you can read everything Datalib has downloaded.
- **Your sign-ins** are encrypted in `~/.latchkey`, but a program
  doesn't need to break that encryption to use them: it can run
  `latchkey curl …`, and latchkey adds your sign-in to the request for
  it. That is handy when it's your own AI agent fetching something for
  you, and dangerous when it's a program you didn't mean to trust.

### A library runs programs

A library is not only data. Its settings, `config.toml`, name the
programs that sync it, and Datalib runs them as you whenever it opens
the library. So **anything that can change the files in a library's
folder can run a program as you**, with access to everything else on
your computer, the next time you open it in Datalib:

- **A library you downloaded or were sent.** The desktop app asks
  whether you trust a library before it opens it, unless you made it
  there. It asks about a copy or a move of your own library too. The
  question lists every program the library's settings name: commands
  that start with `datalib-step` or `datalib-applet` run Datalib's own
  programs, which cover the built-in sources, and any other command
  runs something Datalib didn't ship. Trust only a library whose
  maker you trust. Once you have, Datalib doesn't ask again when its
  settings change.
- **A library in a shared or synced folder**, such as Dropbox: anyone
  else who can change that folder.
- **An AI agent or a tool you gave the library's folder to.** Letting it
  edit the library lets it run programs outside it.

Treat write access to a library like write access to your shell's
startup files, such as `~/.zshrc`.

### How the macOS keychain guards a secret

macOS does have one way to give a secret to one program and not the
others: the **keychain**. Each keychain entry carries a list of the
programs allowed to read it. A program on the list is named by who
signed it (a certificate Apple issues to the company that makes it)
and by its name, not by where it sits on disk, so an app keeps its
access when it updates. Any other program that asks gets the "wants
to use your confidential information" prompt. That is how Chrome
guards your cookies and how Mail guards your passwords.

The lock is only as strong as the program holding the key, because a
program on the list has to **refuse orders from strangers**: anything
running as you can start it too. Trusting a general-purpose tool, like
`node`, which runs any script, or `latchkey curl`, which makes whatever
request it's told, means trusting everyone who can run it. Even an app
built for one job can be talked into misusing its access: Chrome, started
with its remote-debugging switch, used to hand its cookies to whoever
asked, until it stopped allowing that switch on your everyday profile.

**latchkey's encryption key is in your keychain**, and a Node you have
allowed can read it without asking. If macOS asks whether `node` may use
your confidential information stored in "latchkey", that is a Node not
on the list yet. Once one is on it, any program running as you can use
your sign-ins.

### What you can do on any computer

- **Run Datalib on a computer where you trust every program you run.**
- **Sign in with read-only access where the service offers it.** A
  Google sign-in made in Datalib asks only to read, and
  [Fastmail](sources/email.md#fastmail) offers read-only access too. A
  Google sign-in stored by an earlier Datalib keeps the access it was
  granted until you sign in to that service again.
- **Sign out of a service you stop syncing:**
  `latchkey auth clear <service>`.
- **Keep your libraries out of Spotlight** if you don't want their
  contents in its results: add `~/Datalib` to the Search Privacy list
  in Spotlight's page of System Settings. Spotlight indexes an ordinary
  library, as it does the rest of your home folder, and not one in the
  protected folder. It indexes an encrypted library while it is open,
  and keeps that index inside the encrypted volume.

## A protected library (macOS 15 or later, experimental)

Tick **Keep it in a protected folder** when you make a new library in
the desktop app. The library then lives in a folder macOS guards for
the Datalib app, signed by Imbue:
`~/Library/Group Containers/LDDYAR29MP.com.imbue.datalib/Libraries/`.
Terminal, an AI agent's shell, Finder or any other app that reaches in
makes macOS ask you first, and the permission lasts through upgrades of
Datalib. A build of Datalib from source is asked too, or refused.

- **An app with Full Disk Access gets in with no prompt**, and so does
  everything it runs: a Terminal holding it got in.
- **Allow lets an app in for as long as it keeps running**, with
  everything running inside it, so say no unless you mean it.
- **Before macOS 15 the option is greyed out**, and says why, because
  macOS guards the folder only from 15 on. A library already in the
  folder still opens, and its row on the libraries screen says "Not
  protected on this macOS".
- **The app keeps what it writes while it runs inside the folder**: the
  server's log, its temp files, and the token and secret that open the
  library's servers. The pages it shows are not kept in the app's web
  cache, which is outside the folder. Map tiles are the exception: once
  you turn OpenStreetMap on, they are kept in a folder all your libraries
  share.
- **Nothing hands the library to another app.** The folder button on a
  protected row is disabled, and **Browse** refuses a protected
  library's raw stores, since Finder or Terminal would have to be let
  in, and would stay in.
- **Everything the app runs can read the protected folder**, whichever
  library it has open, so once you have a protected library:
  1. A library outside the folder opens only once you've said you trust
     it, and the question says that it can read your protected
     libraries. The libraries you had before you made the folder are
     asked about once more.
  2. Steps find programs only in the system's folders. A custom step
     that runs a program from Homebrew names its full path, such as
     `/opt/homebrew/bin/uv`.
  3. Variables set with `launchctl setenv` no longer reach the app's
     steps.
- **An ordinary library can still read your protected ones.** Any
  program running as you can change what an ordinary library runs, and
  it runs inside the app when you next open it. If that matters to you,
  keep every library you open in the protected folder.

### Its sign-ins

The library starts with no sign-ins, in a latchkey store of its own
inside it, whose key is the keychain item
`Datalib Latchkey - <folder name>`. You sign in to its sources in
Datalib, and `latchkey curl` run anywhere else cannot find them; what
you signed in to in `~/.latchkey` stays as reachable as it was. CalDAV
and CardDAV on a server of your own cannot sign in in a protected
library yet, because that sign-in is made in a terminal, which signs in
to `~/.latchkey` instead.

**Only the folder protects these sign-ins, not the keychain.** The
keychain item lets in the Node inside the Datalib app, and macOS judges
a program by who signed it, not by who started it, so any program
running as you can run that Node and get the key without a prompt.
Whatever reaches the library's files gets the sign-ins too: an app you
said Allow to, an app with Full Disk Access, or a copy of the files
made outside the folder.

- **The keychain item goes by the folder's name.** Rename the folder and
  the library looks for a new item, and its sign-ins are refused until
  the old name is back.
- **An earlier Datalib copied `~/.latchkey` into the protected folder.**
  Nothing reads that copy now, so a library that used it needs you to
  sign in again; its downloaded data is untouched. The copy stays until
  you remove it from Terminal, and macOS asks first.

### Deleting one

Deleting a protected library is permanent. After a confirmation that
says so, the app removes its folder and then its keychain item, and
nothing goes to the Trash, where the sign-ins would sit outside the
folder with their key still available. If only the keychain item is
left, the app says so and names it.

### What is not yet known

- Whether an agent could get in by running one of Datalib's own
  programs directly.
- Whether the Datalib app itself gets in without asking.

It does not stop a program determined to steal from you, which can try
to steer Datalib itself.

### When macOS asks to "access data from other apps"

This dialog is what guards a protected folder, and it tells you very little.
macOS writes it, not Datalib, so Datalib cannot make it clearer. It names the
app asking, which is the app an agent or a command runs inside, such as Claude
or Terminal. It does not name the folder, the file or the command.

So the same dialog can come from something routine: an AI agent running `docker`
inside Claude has brought it up. And saying **Allow** to it lets that app into
your protected libraries too: one Allow, given when Terminal asked for Docker's
data, let Terminal list Datalib's protected folder with no second dialog. The
dialog gives no sign that it does this.

- **If you did not expect it, say no** and see what breaks.
- **If you said Allow, quit that app when you are done.** The permission is meant
  to last until the app quits, and everything running inside the app shares it,
  including every agent.
- **Run what keeps asking from a different app.** Docker commands you run in
  Terminal make Terminal the one asking, not the app your agent runs in. An
  agent running inside that Terminal still shares its permission.

### Which apps have you let in? (macOS)

A protected folder is only as closed as the permissions you've handed
out. macOS makes it easy to leave a door unlocked and hard to remember
that you did: most file permissions never expire, nothing shows when
an app last used one, and the list is spread across several panes of
System Settings → Privacy & Security (**Full Disk Access**, **Files &
Folders**, **App Management**, **Automation**).

To see them all in one place, run this in a terminal that has Full
Disk Access, because the lists it reads are themselves protected. It
prints the file permissions from both of the lists macOS keeps, one for
your account and one for the whole computer, and changes nothing:

```sh
for db in "$HOME/Library/Application Support/com.apple.TCC/TCC.db" "/Library/Application Support/com.apple.TCC/TCC.db"; do
  echo "== $db"
  sqlite3 -readonly -header -column "$db" "
    SELECT replace(service,'kTCCService','') AS service, client,
           CASE auth_value WHEN 0 THEN 'denied' WHEN 2 THEN 'allowed' WHEN 3 THEN 'limited' ELSE auth_value END AS auth,
           datetime(last_modified,'unixepoch','localtime') AS changed
    FROM access
    WHERE service LIKE 'kTCCServiceSystemPolicy%' OR service LIKE 'kTCCServiceFileProvider%'
    ORDER BY service, client;"
done
```

Reading the result:

- **`SystemPolicyAllFiles` with `allowed` is the row to check first.**
  That app has Full Disk Access, so a protected folder won't stop it: a
  Terminal holding that permission got in with no prompt.
- **A terminal on that list passes its access on.** Everything you run
  from that terminal gets it too, including an AI agent and any script
  a build happens to run, so assume they can reach a protected folder
  as well. Once you've read the list, consider switching the terminal
  off again.
- **`SystemPolicyAppData` is the permission that guards a protected
  folder.** A row there records how macOS last answered that app. The
  `auth` column can show a plain number here: Apple doesn't document
  these values, and we haven't confirmed what `5` means.
- **`denied` is a door that is shut.** The app asked and was refused,
  or you switched it off.
- **A `client` that is a path rather than an app id** is a program with
  no app id of its own: a command-line tool, or a build of your own.
  Its permission stays on the list after the program is gone.

The list doesn't show everything an app can read. macOS guards only
some places, and an app that isn't sandboxed can read the rest of your
home folder, such as `~/.ssh`, without ever asking, so it has no row
for them. A short list doesn't mean your files are locked down.

## An encrypted library (macOS, experimental)

Tick **Encrypt it** when you make a new library in the desktop app. Its
folder then holds an encrypted disk image, `library.sparsebundle`, and
every copy of it, in a backup or a cloud folder, is unreadable without
its key. The key is sealed to this Mac's Secure Enclave, in the
library's own folder, and is not in the keychain.

- **You are shown a recovery key once**, and the library opens only
  after you say you saved it. Keep it: it is what opens the library on
  another Mac, or when this one cannot. In Finder, Control-click the
  library, choose **Show Package Contents**, double-click
  `library.sparsebundle` and type it. Datalib itself has no field for
  it yet.
- **Opening the library asks for your fingerprint or your login
  password**, in a prompt that names Datalib and says "open the library
  “<name>”". Cancel leaves the libraries screen up, saying the library
  is still locked.
- **While it is open, it protects nothing:** the library is then an
  ordinary folder to every program running as you.
- **Closing the library or quitting the app locks it again**, unless a
  program still has a file in it open. The app waits up to a minute for
  it, never forces it, and if the file is still open says so and leaves
  the library unlocked.
- **Deleting it moves its folder to the Trash**, which is safe, since
  what goes there is encrypted. It is refused while the library is
  open.

You can tick **Encrypt it** together with **Keep it in a protected
folder**. Its sign-ins and temp files are then inside the encrypted
volume, and deleting it is permanent, as for any protected library.

**macOS asks to let Datalib "access data from other apps" each time
Datalib starts.** macOS can't tell that the encrypted disk, attached
inside the protected folder, belongs to Datalib, so it treats what is on
it as another app's data. The form says so when both boxes are ticked.

- **Your answer lasts until Datalib quits.** macOS asks again at the next
  launch, whichever you chose.
- **If you say Don't Allow, the library does not open**, and macOS does
  not ask again while Datalib runs. Datalib then says so and offers
  **Quit and Reopen**, after which you can say Allow.
- **If you say Allow**, Datalib and every program it runs, the steps of
  your sources included, can read other apps' data too, not only this
  library's.
- **"Operation not permitted" means macOS said no.** A Datalib that has
  run for a long time can be refused without a dialog, and quitting and
  reopening it is again the way out.

What could be done about it:
[issue #2631](https://github.com/imbue-ai/datalib/issues/2631).

It is not yet known whether macOS makes other apps ask before they read
such a library while it is open, so treat it as no better protected
while open than an encrypted library alone.
