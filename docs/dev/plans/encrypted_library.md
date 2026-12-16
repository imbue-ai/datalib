# An encrypted library, unlocked with Touch ID

**Status: partly built (2026-12-03). The shell makes, opens and closes
an encrypted library (`datalib/tauri/README.md`, "An encrypted library");
§7 says what is built and what is not. §3 holds the measurements from two
rounds of experiments on one Mac; §6 lists what is still to be measured.**

## 1. The problem

A library is a folder of ordinary files. FileVault encrypts the Mac's
disk, but only the disk: every copy of the library made while the Mac
is running is in the clear. A library kept in a Dropbox or iCloud folder
is uploaded as readable files. A Time Machine backup or a copy on an
external drive holds readable files. And while you are logged in, the
library is readable whether or not Datalib is running.

The proposal: a checkbox, **Encrypt this library**, when a library is
made. Datalib then keeps the library inside an encrypted disk image.
Opening the library asks for your fingerprint. Closing it locks it again.
Nothing else about using Datalib changes.

## 2. What macOS offers

**An encrypted sparse bundle** is a disk image that holds a real APFS
filesystem, encrypted with AES-256. On disk it is a folder of 8 MiB
encrypted files called *bands*. It grows as it fills, up to a size set
when it is made; that size is only a ceiling and costs nothing until it
is used. `hdiutil` makes one, attaches it (makes its filesystem
available as a folder) and detaches it, all without admin rights:

```sh
hdiutil create -type SPARSEBUNDLE -fs APFS -encryption AES-256 -stdinpass -size 2t -volname Datalib lib.sparsebundle
hdiutil attach -stdinpass -nobrowse -owners on -mountpoint <folder> lib.sparsebundle
hdiutil detach <folder>
```

`-nobrowse` keeps the volume out of Finder's sidebar and off the
desktop. `-mountpoint` attaches it at a folder we choose, not under
`/Volumes`. `-stdinpass` reads the passphrase from a pipe, so it is never
on a command line.

**The Secure Enclave** is the Mac's security chip. A program can make a
key inside it that never leaves the chip and that the chip will use only
after Touch ID (or, depending on how the key was made, the login
password). CryptoKit's `SecureEnclave.P256.KeyAgreement.PrivateKey`
makes one. What the program gets back is a *key blob*: the key,
encrypted by the chip so that only this chip can use it. The blob can be
stored in any file; it is useless on another Mac.

Together they give Touch ID unlock:

1. At setup, make a random passphrase and create the bundle with it.
2. Make a Secure Enclave key that requires Touch ID.
3. Encrypt the passphrase to that key (ECIES: ECDH with a throwaway key,
   the X9.63 KDF, AES-GCM; the Security framework does all three) and
   store the result next to the bundle.
4. To open the library, ask the chip to decrypt the passphrase. macOS
   shows the Touch ID prompt. The passphrase goes straight into
   `hdiutil attach -stdinpass`.

## 3. What was measured

Measured on an M4 Mac on macOS 26.7.2, with a throwaway Swift program
(about 80 lines, CryptoKit and LocalAuthentication, ad-hoc signed by the
linker) and TNG data only.

| question | result |
|---|---|
| Make an encrypted bundle without admin rights | Works; about 2 s for a 200 GB ceiling, 28 MB on disk when empty |
| Attach it hidden, at a folder we choose | Works; about 0.6 s. The volume reports itself as an external, removable disk image |
| Is the data encrypted on disk? | A file of 2,000 marker lines written to the volume: the marker is found in no band after detach. The same file outside the volume: found |
| A wrong passphrase | `hdiutil: attach failed - Authentication error` |
| A Secure Enclave key that needs Touch ID, from an unsigned program | Works: making the key asks nothing; using it shows the Touch ID prompt, and the bundle attached |
| What the prompt says | The program's name, then our sentence: "**seunlock** is trying to *unlock your Datalib library*". The first part is the asking program's name; the rest is ours |
| Detach while a file on the volume is open | Refused: `Resource busy`, exit 16. Detached once the file was closed |
| The TNG fixture sync (`run_sync_pipeline.py`, opt build, 54 stores, about 25 MB), three runs each, alternating | Plain folder 6.5, 5.3, 5.8 s; inside the bundle 6.7, 6.2, 6.5 s. About 10% slower. Every run exited 0 |
| Space after three syncs, each into a fresh folder deleted before the next | Bundle on disk: 162 MB, for 25 MB of live data |
| Delete everything, detach, `hdiutil compact` | Reclaimed 8.9 MB; 153 MB stayed on disk for an empty volume |
| Does Spotlight index the attached volume? | Attached under `/private/tmp`: nothing found. Attached under the home folder: `mdfind` found the volume's file names within a minute (not their text), and a `.Spotlight-V100` folder appeared on the volume itself, so the index is inside the encryption. A `.metadata_never_index` file at the volume's top did not stop it. After detach the names no longer come back from `mdfind` |

A second round, on 2026-12-03, same Mac and macOS, with a throwaway Rust
program on `objc2-security` and `objc2-local-authentication`:

| question | result |
|---|---|
| A Secure Enclave key from Rust, no Swift | Works: `SecKeyCreateRandomKey` with `kSecAttrTokenIDSecureEnclave`, not permanent, `.privateKeyUsage` and `.userPresence`. Made in 15–60 ms, asking nothing |
| Keeping the key outside the keychain | The key's attributes carry the chip's encryption of it under `toid` (`kSecAttrTokenOID`, from Security's private `SecItemPriv.h`; CryptoKit's `dataRepresentation` is the same bytes), 427 bytes. `SecKeyCreateWithData` with empty data and `toid` in the attributes gives the same key back in a later process: same public key. With the blob as the key data instead, it silently makes a *different* key |
| Sealing the passphrase | `SecKeyCreateEncryptedData` with the public key and `ECIESEncryptionCofactorVariableIVX963SHA256AESGCM`, no prompt: 125 bytes for a 44-byte passphrase |
| Unsealing it | `SecKeyCreateDecryptedData` shows the Touch ID prompt; after a touch, the passphrase came back |
| Our sentence on the prompt | An `LAContext` with `localizedReason` set, passed as `kSecUseAuthenticationContext` when the key is made from its blob: the prompt read "<program> is trying to open the library “Test”" |
| `hdiutil attach`, wrong passphrase | Exit 1, "attach failed - Authentication error"; most other failures also exit 1, so only the message tells it apart |
| `hdiutil attach` of a volume already attached there | Exit 0, nothing changes |
| `hdiutil detach` with a file open on the volume | Exit 16, "Resource busy" |

## 4. The design

### What the person sees

- **New library** gets a checkbox: *Encrypt this library (asks for your
  fingerprint to open it)*. Only on macOS.
- After the library is made, Datalib shows a **recovery key** once, the
  way FileVault does, and says what it is for (§4.3). The person copies
  or prints it.
- **Opening** the library shows the Touch ID prompt. With a fingerprint,
  the library opens as any other does. With **Cancel**, the libraries
  screen stays up and says the library is still locked.
- **Closing** the library, switching to another, or quitting Datalib
  locks it again.
- The libraries screen marks an encrypted library with a lock, and lists
  it whether it is locked or open.

### On disk

```
~/Datalib/<name>/
  library.sparsebundle/   the encrypted volume
  unlock.json             the key blob, the throwaway public key and the
                          encrypted passphrase; no secret in the clear
  data/                   an empty folder; while unlocked, the volume is
                          attached here and this is the data root
```

The launcher's `is_data_root` (`datalib/tauri/src/launcher.rs`) knows a
library by `config.toml` or `system/`. An encrypted one is known instead
by `library.sparsebundle` beside `unlock.json`, so it is listed while
locked. The backend never learns any of this: `datalib-http` is started
with `data/` as its root once the volume is attached there.

### Opening and closing, in the shell

All of it is in the Tauri shell (`datalib/tauri/src/`), as the protected
library is. The decisions go in a pure module beside `protected.rs`
(which files make an encrypted library, the arguments to each `hdiutil`
call, what a given exit code means); `main.rs` runs them.

- **Open**: if `data/` already has the volume attached (a crash left it
  so), use it. Otherwise unlock with Touch ID, attach, then start the
  server.
- **Close**: stop the server and wait for its steps to exit, then
  detach. A refused detach (`Resource busy`) means something still has
  a file open: say which library and retry; never `-force`, which can
  cut off a doltlite write.
- **Quit** closes first.

The Touch ID part is the Security framework's C API, called from Rust
through `objc2-security` (§3, second round), so the shell needs no Swift
helper. The one thing it borrows from outside the public headers is the
name of the attribute that holds the key's blob, `toid`; CryptoKit's
`dataRepresentation` relies on the same thing.

### The recovery key

The Secure Enclave key belongs to one Mac's chip. If the Mac is
replaced, or the library is restored from a backup onto another Mac,
Touch ID cannot open it. The random passphrase itself is the recovery
key: shown once, and typed into a "Unlock with recovery key" field on
the libraries screen. After a recovery unlock on a new Mac, Datalib
makes a new Secure Enclave key there and rewrites `unlock.json`.

### Which Touch ID rule

A Secure Enclave key is made with one of these rules:

| rule | Touch ID | without Touch ID | after adding a fingerprint |
|---|---|---|---|
| `.userPresence` | yes | login password | still works |
| `.biometryAny` | yes | refused | still works |
| `.biometryCurrentSet` | yes | refused | refused: recovery key needed |

**`.userPresence`** is the proposal: a Mac mini or an iMac without a
Touch ID keyboard can use it, and a new finger does not lock anyone out.
The first round tested `.biometryAny`.

### Making an existing library encrypted

Copy it into a new bundle while it is closed, open the copy, then offer
to move the original to the Trash. It needs free space for a second
copy; the screen says how much before starting.

### Deleting one

Deleting the folder deletes everything: the key blob is in
`unlock.json` and nowhere else, so nothing is left in the keychain. The
Trash is safe here, unlike for a protected library: what goes there is
encrypted.

## 5. What it protects, and what it does not

**It protects** every copy of the library made while it is locked: a
cloud folder, a backup, a stolen drive. It also protects the library on
this Mac while Datalib is not running.

**It does not protect** the library while it is open. The attached
volume is an ordinary folder to every program running as you, an AI
agent's shell included. Combined with a protected library (§6), macOS
may still ask before letting another app in; that is not measured.

**Any program can ask the chip to unlock**, since the key blob is in a
plain file and the test program needed no entitlement to use it. What
stops it is the prompt: you see it and must touch the sensor. The name
on the prompt is the asking program's own, so a hostile program can call
itself "Datalib". The prompt is only as good as the person's habit of
touching it only when they just opened a library.

**Linux and Docker** have nothing equivalent without root (LUKS) or FUSE
(gocryptfs). The checkbox is macOS only.

## 6. What to measure before building

- **Inside the protected folder.** Put the bundle and its mount point in
  the group container, open it from the Imbue-signed app, then try to
  list the attached volume from a Terminal without Full Disk Access.
  Does macOS ask, as it does for the container itself? The volume calls
  itself a removable disk, so macOS's separate "Removable Volumes"
  permission may apply instead.
- **A large library.** Time a real library's sync in and out of a
  bundle, on the opt build (`bazel-out/…-opt/bin`), quoting only counts
  and times. Ten percent on 25 MB says little about 50 GB of mail.
- **Space.** How large does a real library's bundle get over a month of
  syncs, against its live size? Does an HFS+ bundle compact better, and
  does doltlite care which filesystem it is on?
- **Spotlight.** The volume is indexed when attached under the home
  folder, into an index on the volume itself (§3). Still to check: whether
  any of it, the file names above all, reaches the Data volume's own
  index, and whether `mdutil -i off` on the attached volume (it answered
  "unknown indexing state" and exit 0) keeps it off across attaches.
- **A bundle in Dropbox.** Whether the band files sync cleanly while the
  volume is detached, and what happens if two Macs open it. The answer
  to the second is probably "it breaks", which the shell would have to
  prevent with a lock file beside the bundle.
- **Sleep and screen lock.** Whether to lock the library when the screen
  locks. A detach refused while a sync runs means this can only be "lock
  when idle".

## 7. What is built

Built, in the desktop shell (`datalib/tauri/`):

- The checkbox, **Encrypt it**, in "New library" on macOS; the recovery
  key, shown once, with "I've saved it" before the library opens.
- Opening with Touch ID or the login password, and the libraries screen
  saying a library is still locked when the prompt is canceled.
- Locking on close, switch and quit, waiting for the runner and its steps.
- Listing a locked library with a lock, deleting one to the Trash.
- `//datalib/tauri:encrypted_test` and `//datalib/tauri:launcher_test`
  cover the decisions; the Secure Enclave calls are not under any test,
  since they need a person at the sensor.

Not built:

- **"Unlock with recovery key"** on the libraries screen, and making a new
  Secure Enclave key on a new Mac after it. Finder's own password prompt
  for the bundle takes the recovery key meanwhile.
- **Making an existing library encrypted.**
- **A library both protected and encrypted** can be made, by ticking
  both boxes, but the first item of §6 is still not measured: whether
  macOS guards the volume attached inside the protected folder is unknown.
- **A `datalib:` link to a locked library** finds no library: its id is
  inside the volume. Opening the library first, then the link, works.
- **Two Macs and a cloud folder** (§6): nothing stops a second Mac from
  attaching the same bundle.
- **A library made but never opened** (the app quit on the recovery key)
  stays attached until it is next opened: quitting locks only the open
  library.
