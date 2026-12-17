# Nebula

Nebula lets an AI coding agent (Claude Code) get a shell script run somewhere it cannot reach:

- on a **remote server** where the human only has a (web) terminal, or
- on **this machine in the human's own terminal**, typically because the script needs `sudo`.

The agent registers a script. The human gets a short one-liner (printed, and already on the clipboard) and pastes it. Nebula captures the output, and the agent's blocking `nebula run` command exits when the run is done, which wakes the agent. Nobody copy-pastes output.

```
agent                                  human
-----                                  -----
nebula run --remote check.sh   --->    pastes:  (curl … || wget -qO- …) | sh     on the server
   (blocks, streams output)    <---    output + exit code come back through the tunnel
exits with the script's exit code
```

One binary, three roles: `nebula daemon` (systemd user service), the CLI the agent uses, and `nebula go <id>` which the human runs for local runs.

## Security model, in plain words

- **Nebula does not check, sandbox or block what a script does.** Whoever pastes the one-liner runs that script with their own rights. The agent is instructed (see `nebula skill`) to say clearly beforehand whether a script only reads or also changes things. Read that statement; `nebula show <id>` prints the exact script.
- **The human triggers every run by hand.** The daemon never executes anything. It only hands out a script when asked for it with the right link, and stores what comes back.
- **Links are unguessable and single use** by default. Each run has a random 192-bit token in its URL. `GET /r/<token>` works exactly once, only while the run is pending, and only until its TTL (15 minutes by default). After that it is an empty 404 forever. Result uploads are accepted only between that fetch and the "done" message. *Any* single request uses the link up, so paste the one-liner only into the target terminal: a chat app that fetches a link preview would burn it (nothing runs, but you need a new run). `--uses N` (opt-in, see below) lets one link be fetched up to N times; each fetch gets its own execution with its own secret callback token, so one execution can never write into another's output. Unknown, used-up and expired links all get the same empty 404.
- **The listener is on `127.0.0.1` only.** The outside world reaches it solely through the `cloudflared` quick tunnel, which exposes the whole listener. Therefore the listener has **no control or admin API at all**: only the per-run routes exist, everything else is an empty 404. Everything else (registering, listing, cancelling) goes through the local database file.
- **Local runs are never served through the tunnel**, and the callback address inside a script wrapper comes from Nebula's own records, not from the request's `Host` header.
- **The database is plain, unencrypted SQLite** at `~/.local/share/nebula/nebula.db` (file mode 0600, always). Its directory is created 0700; an existing directory is tightened to 0700 only if it holds nothing but Nebula's files, otherwise (e.g. `NEBULA_HOME=~/Desktop`) it is left alone and a warning is printed if other users can access it. It holds every script and every captured output, permanently, until you `nebula rm` them. Anyone who can read your files can read it. Output also ends up in the agent's transcript. For sensitive output use `--delete-after`; better, write scripts that print counts instead of rows.
- **Deleting really removes the bytes from the database files.** `--delete-after`, `nebula rm --output-only` and `nebula rm` overwrite the deleted rows with zeros in `nebula.db` (SQLite `secure_delete`) and then fold and truncate the write-ahead log, so neither the output nor (after `rm`) the script and the token can be found in `nebula.db`, `-wal` or `-shm` afterwards. The truncation happens right after the delete; if another Nebula process is in the middle of a read at that moment it is retried for 3 seconds, and if that still fails it happens with the next deletion or the daemon's checkpoint (every 30 s while the daemon runs). Not covered: what the filesystem or SSD keeps of overwritten blocks, backups and snapshots, the agent's transcript, terminal scrollback.
- **BusyBox `wget` does not verify TLS certificates.** On a remote host that has only BusyBox, the script is downloaded (and results are uploaded) over TLS without checking the certificate; someone who can intercept that host's traffic could substitute the script. With curl or GNU wget certificates are verified.
- **Scripts and output travel through Cloudflare** for remote runs (TLS to Cloudflare, then the tunnel). Do not put secrets in scripts.
- By default the far terminal shows only short `nebula:` status lines, not the script's output, because that screen may be logged. `--echo` shows it there too.
- A download that is cut off executes nothing (the wrapper is one function, called on its last line), and the wrapper refuses to run if the script's sha256 does not match.
- Output is capped at 50 MB per run; request bodies are capped (8 MiB per output request, 4 KiB for the others). The wrapper uploads output in chunks of 256 KiB and halves the chunk after every failed post, down to 16 KiB, so a slow link (tested at 6 KiB/s) still delivers everything.
- **The listener is defensive**, because the internet can reach it: a request for an unknown, finished or not-yet-fetched run is answered 404 before any of its body is read; at most 4 output uploads are buffered at a time (32 MiB); a connection must send its first byte within 3 s and its complete request head within 5 s; a body must arrive within 60 s and, after the first 5 s, at an average of at least 8 KiB/s (a trickling upload is dropped with 408 instead of holding an upload slot); a connection serves one request and lives at most 100 s; at most 128 connections are open at once. These limits stop slow or idle clients from the internet. **Known local-only limit:** a process on this machine that keeps opening idle connections (128 of them, re-opened every few seconds) or slow uploads can keep the listener busy and delay or block real runs. This cannot be done through the tunnel (cloudflared holds its own few connections to the listener); it needs code running locally as some user, which could do worse anyway, so it is accepted and not defended against.
- **Where a link was fetched from is recorded, not verified.** For every fetch the daemon stores, on the run (or on that execution of a `--uses N` run), the address, the country and the User-Agent of the request. Through the tunnel the listener itself only ever sees cloudflared on `127.0.0.1`, so the address is taken from the `CF-Connecting-IP` header, else the first entry of `X-Forwarded-For`, else the socket peer; the country is `CF-IPCountry`. The far-side wrapper adds the output of `uname -srm` to its "started" report. All of this is input from the other side: a value is stored only if it parses as an IP address (address), is two letters or digits (country), or after being reduced to at most 120 printable ASCII characters (User-Agent, OS). **Any process on this machine can send these headers to the listener itself and so record any address it likes**, and the far side can report any OS; through the tunnel Cloudflare sets `CF-Connecting-IP` itself. Treat the fields as a hint about where a script went, never as proof, and note that they are personal data kept in the database until `nebula rm`. They decide nothing: which requests get a script and which a 404 is exactly as before, and nothing more is read from a request for them.
- **Inlined results are untrusted.** With `--tmux-inline` a short output line from the far side is typed into the agent's tmux pane (which may be a shell prompt). Escape sequences are removed and then every character outside a fixed ASCII allow-list (letters, digits, space, `. , : - _ / = + %`) is replaced by `_`, with runs collapsed. The same is done to the run's name. So the typed line contains no `$`, backtick, quote, backslash, `!`, `;`, `&`, `|`, `<>`, `()`, `{}`, `*?`, `~`, `@`, `#`, bracket or any non-ASCII character from the run; the fixed parts are only `[nebula:`, the state, `#<id>`, `exit:<n>`, `result` and the two pairs of quotes around name and result. Typed at an idle zsh (also `zsh -f`), bash or dash prompt such a line executes nothing (at worst "command not found" or "bad pattern"); the e2e test checks this in real panes. The *words* still come from the other machine, and an agent must treat them as data. The inlined text is never stored: the run records `result <N bytes inlined>` instead.

## Install

Needs Rust (built with 1.94), a C compiler (bundled SQLite), and `cloudflared` in `PATH` for remote runs.

```sh
cargo build --release
install -m 755 target/release/nebula ~/.local/bin/nebula    # or anywhere in PATH
nebula service install        # Linux: writes ~/.config/systemd/user/nebula.service, enables and starts it
                              # (macOS: a launchd agent, Windows: a scheduled task, see below)
nebula status
```

`nebula service install --dry-run` prints the unit file and the `systemctl` commands without doing anything. `nebula service uninstall` removes it again. Without systemd, run `nebula daemon` in a terminal.

Give the skill to Claude Code:

```sh
mkdir -p ~/.claude/skills/nebula && nebula skill > ~/.claude/skills/nebula/SKILL.md
```

Clipboard: uses `wl-copy`, `xclip` or `xsel` if installed; otherwise the Wayland data-control protocol; otherwise X11 (XWayland on GNOME). No external tool is required. The clipboard content lives in the `nebula run` process, so it is available until that command exits.

### macOS

Nebula builds and runs natively on macOS (tested on macOS 26, Apple Silicon; `cargo build --release`). Everything works as on Linux, including `nebula go` with `sudo`, `--tmux` and `--on-done`; the far side still gets the same POSIX `sh` one-liner and wrapper. What differs on this side:

- **Needs** `cloudflared` (`brew install cloudflared`; found in `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, or `NEBULA_CLOUDFLARED`).
- **Database**: `~/.local/share/nebula/nebula.db`, as on Linux (`NEBULA_HOME` / `XDG_DATA_HOME` still apply), with the same 0700/0600 modes.
- **Daemon**: `nebula daemon` in a terminal, or `nebula service install` (`--dry-run` prints it), which writes the launchd agent `~/Library/LaunchAgents/io.github.alter-team.nebula.plist` and loads it with `launchctl bootstrap gui/<uid>`. It starts at login and is restarted if it exits (`KeepAlive`, 2 s throttle); `AbandonProcessGroup` keeps still-running completion hooks alive when it stops, like `KillMode=process`. launchd has no journal, so the daemon logs to `daemon.log` next to the database. `nebula service status` / `uninstall` query and remove it (`launchctl print` / `bootout`).
- **cloudflared** cannot get a parent-death signal (Linux only). Instead `nebula tunnel-exec` starts a small detached `nebula tunnel-watch` before it execs cloudflared; the watcher waits on both pids with kqueue and sends cloudflared SIGTERM when the daemon exits, even by SIGKILL. A leftover from an earlier daemon is still stopped on the next start (its command line is checked first).
- **Processes** are found through libproc and `sysctl(KERN_PROCARGS2)` instead of `/proc` (stopping a `nebula go` script and what it started, recognising the daemon and hook runners); hostname, OS (`Darwin <release> <arch>`), terminal (`/dev/ttys003`) and user name come from `uname`, `ttyname` and the directory service.
- **Clipboard**: `pbcopy`. The pasteboard keeps the content after `nebula run` exits, so no holder process is needed with `--detach`.
- **Tests**: `cargo test` runs everything, including `tests/e2e.sh`, which needs `wget` (`brew install wget`); `tmux` and `busybox` sections run when installed.

### Windows

Nebula also builds and runs natively on Windows 10/11 (x86_64, MSVC toolchain, `cargo build --release`). Remote runs work exactly as on Linux: the far side still gets the same POSIX `sh` one-liner and wrapper. What differs on this side:

- **Needs** `cloudflared.exe` (found in `PATH` or `Program Files\cloudflared`, or `NEBULA_CLOUDFLARED`) and, for `nebula go` and `--on-done`, Git for Windows: its `bin\sh.exe` is used (or `NEBULA_SH`).
- **Database**: `%LOCALAPPDATA%\nebula\nebula.db` unless `NEBULA_HOME` is set. A directory Nebula creates (or one holding only its files) gets a protected ACL: only the current user and SYSTEM, inherited by the database files. This is the 0700/0600 of Linux.
- **Daemon**: `nebula daemon` in a terminal, or `nebula service install` (`--dry-run` prints it), which registers a per-user scheduled task `Nebula` (no admin needed) that starts at logon and runs `conhost --headless nebula service-run`; that process restarts the daemon if it exits (2 s, backing off to 60 s) and logs to `daemon.log` next to the database. `nebula service status` / `uninstall` query and remove it; uninstall also stops the running daemon. Completion hooks that are still running survive a stop, like `KillMode=process`.
- **cloudflared** is started suspended inside a kill-on-close job object and then resumed, so it dies with the daemon even if the daemon is killed; a leftover from an earlier daemon is still stopped on the next start (its command line is checked first).
- **`nebula go`** runs the script with Git's `sh` inside a job object; `nebula cancel` stops the whole job (exit 143). Ctrl-C reaches the script, not Nebula. `sudo` has no meaning; there is no root refusal. The recorded OS is `Windows <version> x86_64`.
- **`--on-done`** runs through Git's `sh -c` (same `NEBULA_*` variables), or `cmd /c` if no `sh` is found; it is killed after 30 s together with everything it started (job object).
- **`--tmux`** is refused (exit 125); use `--on-done`. The clipboard is the Windows clipboard (it keeps the content after `nebula run` exits).
- **Tests**: `cargo test` runs the unit tests, `tests/motherapp.rs` and `tests/page.rs`; `tests/e2e.sh` needs Linux (`/proc`, `wget`, `pgrep`, `script`, tmux, POSIX modes) and is skipped.

## Usage

The agent:

```sh
nebula run --remote --name disk-check /tmp/disk-check.sh    # in the background; blocks until done
nebula run --local  --name restart-nginx /tmp/restart.sh
```

`nebula run` prints the run id and the one-liner, then blocks, printing state changes and the output as it arrives, and ends with

```
nebula: run 42 finished exit=0 bytes=1234 host=web-1
```

The human, for a remote run, pastes on the server (works with curl or with only BusyBox `wget`):

```sh
sh -c 'u=$1; s=$( (command -v curl >/dev/null 2>&1 && curl -fsS "$u") || wget -qO- "$u") || s=; [ -n "$s" ] || { echo "nebula: could not download the script ..." >&2; exit 1; }; printf "%s\n" "$s" | sh' nebula https://….trycloudflare.com/r/<token>
```

and for a local run, in their own terminal on this machine:

```sh
nebula go 42
```

`nebula go` needs neither the daemon nor HTTP; it runs the script in the terminal's foreground (so `sudo` can prompt), shows the output live and records it. Put `sudo` on the lines that need it inside the script; `sudo nebula go` is refused, because root has a different database.

A script that wants a typed confirmation reads it from `/dev/tty`; that works in both modes. Do not read stdin: through the pasted one-liner it is `/dev/null`, with `nebula go` it is the terminal.

Other commands:

```
nebula wait <id> [--timeout SECS]     re-attach to a run and block until it finishes
nebula output <id>                    complete raw output
nebula status                         daemon, port, tunnel address, open runs
nebula list [-n N]                    recent runs
nebula show <id>                      metadata (also where it was fetched from and the far side's OS) and script
nebula cancel <id>                    cancel a pending or running run
nebula rm <id> [--output-only]        delete a finished run, or only its output
nebula skill                          print the embedded SKILL.md
nebula motherapp install|uninstall    show the runs in motherapp (see "In motherapp")
```

`run` options: `--name`, `--note`, `--ttl SECS` (link lifetime, default 900), `--timeout SECS` (how long the command waits, default 3600; the run stays valid), `--echo`, `--delete-after`, `--no-clipboard`, `--max-print BYTES` (default 262144), `--stale-after SECS` (default 600, minimum 30, see "Lost runs"), `--uses N` (default 1, see below), and the completion options below.

### Being told when a run is over: `--on-done`, `--tmux`, `--detach`

By default the agent keeps `nebula run` blocking in the background and is woken when it exits. The alternative needs no waiting process:

```sh
nebula run --remote --detach --tmux --name disk-check /tmp/disk-check.sh
```

- `--detach` prints the id and the one-liner and returns 0 at once. A small background process (`nebula clipboard-hold`) keeps the clipboard until the link is fetched, the run ends or the TTL passes, then exits; it is only started when the clipboard content would otherwise vanish with the command.
- `--tmux` types one line into a tmux pane and presses Enter when the run reaches an end state. Without a value the pane is `$TMUX_PANE` and the server socket comes from `$TMUX`, both read when the run is registered and stored with it (the daemon runs outside tmux). `--tmux=TARGET` names any pane `tmux -t` accepts. The pane is not looked at first: the line is typed even if somebody is typing there. If the pane or server is gone, the notice is skipped and that is recorded.
- The line is one of

  ```
  [nebula: done #42 exit:0]
  [nebula: done #42 "disk-check" exit:3]
  [nebula: done #42 "db-import" exit:0 result "Db inserted 42 lines"]
  [nebula: expired #42]   [nebula: cancelled #42]   [nebula: lost #42]
  ```

  i.e. `[nebula: <state> #<id> ["<name>"] [exit:<code>] [result "<text>"]]`.
- `--tmux-inline` adds `result "<text>"` when the complete output is a single line of at most 200 bytes after trimming; otherwise the plain form is sent and the output is read with `nebula output <id>`. The text is reduced to the allow-list (see the security model), so it is a lossy preview, not the output.
- `--on-done '<command>'` is the generic hook: run once through `sh -c` with `NEBULA_RUN`, `NEBULA_STATE` (`done`, `cancelled`, `expired`, `lost`), `NEBULA_EXIT` (empty if there is none), `NEBULA_BYTES`, `NEBULA_HOST`, `NEBULA_USER`, `NEBULA_NAME`, `NEBULA_NOTE`, `NEBULA_TARGET`, and `NEBULA_EXECUTION` (see `--uses`; `NEBULA_RUN` is then `42.2`). It is killed after 30 seconds. Its exit status is recorded on the run (`nebula show <id>`) and never affects the run's result.
- A hook fires **at most once per run** (per execution with `--uses`); the guard is a conditional update in the database. The daemon notices finished runs twice a second, `nebula go` notices its own run, and when no daemon is running the Nebula command that ends or notices the end of a run (`cancel`, `wait`, `status`, `list`, `show`) does. Whoever notices claims the hook and starts a detached `nebula hook-run <id>` in its own process group, which records its pid on the run, runs the hook (30 s limit) and records the result; `nebula go` and `nebula cancel` return at once. The hook runs with the environment and working directory of whichever process started it, normally the daemon's: rely only on the `NEBULA_*` variables. The systemd unit uses `KillMode=process` so a daemon restart does not kill running hooks. Without a daemon, an expired or lost run's hook fires only when one of those commands is next run.
- **Exactly-once wins over at-least-once.** If the runner dies (killed, machine reboot) or the claimant dies between claiming and starting it, the hook is not retried: 45 s after the claim, with no live runner, it is recorded as `unknown (runner died)` (`nebula show`). A hook command whose runner was killed is not killed with it and may still finish on its own.
- `--tmux`/`--on-done` also work without `--detach`; then both the blocking command and the hook report. Note that with `--delete-after` a blocking `nebula run` may erase the output before the hook reads it, in which case the notice has no inline result.

### One link, several executions: `--uses N`

Single use is the default and should stay the normal case. `--uses N` (1-1000, default 1) lets the link be fetched up to N times, `--uses 0` any number of times until `--ttl`; the TTL keeps its meaning (no new fetches after it), executions already running carry on. Each fetch, and each `nebula go <id>` for a local run, starts a separate **execution** `42.1`, `42.2`, ... with its own state, output, exit code, host, lost detection and hook (`[nebula: done #42.2 exit:0]`). Internally an execution is a row of its own linked to the run, so execution rows also use up numbers: run ids may skip.

- A blocking `nebula run` / `nebula wait 42` prints every execution's state lines prefixed with its id (`nebula: [42.2] started on host web-2 as root`) and each execution's output as one block when it has ended (within one shared `--max-print`), then a summary. It exits when the link takes no more fetches (N reached, TTL passed, or cancelled) and every execution has ended. Exit code: the highest Nebula code among the executions if there is one (124 lost, 123 cancelled), else the highest script exit code; 121 if the link expired with no execution, 123 if it was cancelled.
- `nebula output 42.2`, `nebula wait 42.2`, `nebula show 42.2`, `nebula cancel 42.2`, `nebula rm 42.2` address one execution. `nebula output 42` refuses and lists the executions; `nebula show 42` lists them; `nebula cancel 42` closes the link and cancels the executions in progress; `nebula rm 42` removes the run with all executions.
- With N=1 nothing changes: no executions, the run itself is fetched once.

### What is recorded about where a run went

`nebula show <id>` prints, besides host and user:

```
executed via: http
os:           Linux 6.8.0-45-generic x86_64        uname -srm on the machine that ran it
fetched from: 203.0.113.9 (NL)                     address and country of the request for the link
fetched with: curl/8.5.0                           its User-Agent (curl, GNU Wget, BusyBox "Wget")
```

For a local `nebula go` run there is no fetch: it shows `os:` (this machine's, from `/proc`) and `terminal:` (`/dev/pts/3`, or `-` when stdin is no terminal). Runs recorded before these fields existed show `-`; an existing database gets the new columns the first time a newer `nebula` opens it. A wrapper fetched from an older daemon sends no OS, and an older daemon ignores the one a newer wrapper sends. These values are untrusted, see the security model above.

### Lost runs

A run that was fetched but does not report "started" within 2 minutes, or that is running and has shown no sign of life (an output post, also one still uploading, or a heartbeat, which the wrapper sends after ~10 s without anything else) for `--stale-after` seconds (default 600, minimum 30 = 3x the heartbeat), is moved to the end state `lost`. `nebula run`/`wait` then exit 124 and hooks fire. Whatever output arrived stays readable. A lost run accepts no further posts; if the far side comes back later it keeps its output in a temp file and prints the path. The daemon checks every 2 seconds; without a daemon the waiting command does.

### Exit codes of `run` and `wait`

| code | meaning |
|------|---------|
| 0-255 | the script's exit code (the `finished exit=N` line is authoritative) |
| 120 | `--timeout` elapsed; re-attach with `nebula wait <id>` |
| 121 | the link expired before it was fetched |
| 122 | daemon not running, or no tunnel |
| 123 | the run was cancelled |
| 124 | the run was lost (see "Lost runs") |

With `--uses` other than 1 see the rule in "One link, several executions".
| 125 | other Nebula error |
| 2 | bad command line |

### Environment

| variable | effect |
|----------|--------|
| `NEBULA_HOME` | directory of `nebula.db` (default `$XDG_DATA_HOME/nebula`, i.e. `~/.local/share/nebula`) |
| `NEBULA_PORT` | daemon port (default 7411). Clients read the port from the database. |
| `NEBULA_NO_TUNNEL=1` | daemon does not start `cloudflared` (local runs only) |
| `NEBULA_TUNNEL_URL` | daemon does not start `cloudflared` and announces this fixed public address instead (your own reverse proxy or named tunnel; also used by the tests) |
| `NEBULA_CLOUDFLARED` | path of the `cloudflared` binary |
| `NEBULA_SH` | Windows only: the `sh.exe` used by `nebula go` and `--on-done` (default: Git for Windows) |

The daemon is built on `tokio` and `hyper` (not `axum`: its `serve` has no header-read or idle timeouts, which a listener exposed through a tunnel needs).

`nebula service install` copies whichever of these are set into the unit file.

## In motherapp

motherapp is a locally served control panel whose tools are separate processes. Nebula can be one of them: a page with the open runs and the history, each run's script and output (followed live while it runs), buttons to copy a pending run's one-liner, to cancel, and to delete a run or only its output, and a notification when a run finishes, fails, is lost, or its link expires unused.

```sh
nebula motherapp install      # writes manifest.json and page.ts to ~/.config/motherapp/tools/nebula/
systemctl --user restart motherapp
```

`install` writes the absolute path of this executable into the manifest (so install the binary first, and run it again if the binary moves); if `NEBULA_HOME` is set it is passed on as `serve --home`. `--dir DIR` names another folder, `--dry-run` only prints. `nebula motherapp uninstall` removes the two files again. The sources of both files are in `motherapp/` and are embedded in the binary.

motherapp starts `nebula motherapp serve` and talks to it over stdin/stdout (JSON-RPC 2.0, one message per line; it exits when stdin closes). What that process does and does not do:

- **It only reads the database**, every 1.5 s, through a read-only connection with no statement left open between two polls, so it never delays a secure delete. It does not expire links, mark runs lost or fire hooks: that stays with the daemon and the CLI. Without a database it creates none.
- **Cancel and delete go through the same code as `nebula cancel`, `nebula rm` and `nebula rm --output-only`**, with the same refusals and messages. The page asks before each.
- **What it publishes is metadata only**: id, target, state, name, exit code, host, user, byte counts, timestamps, and whether the daemon runs and its tunnel is up. motherapp caches that and shows it to every browser it serves, also on the LAN if that is switched on there. **Output, script text, the note, the token, the tunnel address and the one-liner are never in it**, nor in a log line or a notification (a notification says "disk-check finished" or "#42 failed (exit 3)", nothing more). They are returned only by the actions `view` and `oneLiner`, which the manifest lists under `localActions`: motherapp refuses those for any browser that is not on this machine.
- `view` returns output from a byte offset, at most 256 KiB per call (when there is more, the newest part; with `forward` the next part, which is how the page reads all of it), decoded as UTF-8 with invalid bytes replaced. `nebula output <id>` remains the way to get all of it, byte for byte.
- **Where a link was fetched from (address, country, User-Agent), the far side's OS and the terminal are also only in `view`'s result**, shown in the run's details on this machine; they are never in the published state, a log line or a notification.
- The page colours the script as POSIX shell (a small tokenizer in `motherapp/page.ts`; a script whose `#!` names python, perl, node and the like is shown plain) and shows the output's ANSI colours in the theme's own colours; other escape sequences are not displayed. Two small copy buttons: the script, and the **complete** output as plain text without escape sequences, fetched page by page whatever the box shows (of more than 8 MiB the newest 8 MiB, and the page says so).
- The page shows the newest 100 runs plus everything still open. An execution of a `--uses N` run is listed under its run as `42.2`, with its own output.

## How it works

The SQLite database is the only channel between the parts: the CLI inserts a run and polls it every 250 ms; the daemon serves and updates the same rows; `nebula go` writes to it directly. Several agents can use it at the same time, each run is independent.

The daemon supervises `cloudflared tunnel --no-autoupdate --url http://127.0.0.1:<port>`, records the `https://….trycloudflare.com` address, and restarts it with backoff when it dies. cloudflared is started through `nebula tunnel-exec`, which sets a parent-death signal before exec, so it is terminated by the kernel even if the daemon is killed with SIGKILL (a leftover from an older daemon is also stopped on the next start). A quick tunnel gets a new address on every start; if that happens while a link is still unfetched, `nebula run` prints the new one-liner.

`GET /r/<token>` returns a POSIX `sh` wrapper that embeds the script in a quoted heredoc, runs it with `sh`, and posts output every ~2 s (with byte offsets, so retries never duplicate), a heartbeat when idle, and finally the exit code. If the result cannot be delivered it keeps the output in a temp file and prints its path. If the wrapper's own shell is killed, its background poster notices within a second, sends the script's shell SIGTERM and, if it is still alive 5 s later, SIGKILL, then reports exit 137 and removes the temp files.

A script is stored with a final newline (one is added if missing), so its bytes and sha256 are the same in `nebula show`, in `nebula go` and on the far side.

## Tests

```sh
cargo test                 # unit tests, tests/e2e.sh on two free ports (temp NEBULA_HOME, no tunnel),
                           # tests/motherapp.rs (drives `nebula motherapp serve` over stdio), and
                           # tests/page.rs (runs motherapp/page.test.mjs if a Node 22.6+ is found)
tests/e2e.sh target/release/nebula
```

The end-to-end script uses `curl`, `wget`, `sqlite3`, and, when installed, `busybox`, `script` (for a pty) and `tmux` (a private server on its own socket). It takes about three minutes.

## Limits

- Linux (systemd user service, `/proc`), macOS and Windows (see "macOS" and "Windows" above); other Unixes are untested.
- `nebula cancel` cannot stop a script that is already running on a remote machine; it only invalidates the run. A local `nebula go` run is stopped together with the processes it started (SIGTERM, SIGKILL after 5 s). They are found through `/proc` rather than by process group, because the script has to stay in the terminal's foreground group for `sudo` and `/dev/tty`; processes running as root through `sudo`, and ones that detached themselves, cannot be signalled.
- When the far-side wrapper is killed, the script's own shell is stopped (TERM, then KILL after 5 s), but commands that shell had started may run on.
- Output passes through pipes/files, not a pty, so programs see a non-terminal stdout (no colours, block buffering in some tools).
- The `wget` on the far side must support `--post-file` and `--header` (GNU wget does; BusyBox wget does when built with long options, which is the usual configuration - tested with BusyBox 1.36.1). Very old BusyBox builds without it cannot report back; the wrapper then says so and runs nothing.

## License

[PolyForm Noncommercial 1.0.0](LICENSE.md): free to use, change and share for any noncommercial purpose; selling it or using it commercially needs separate permission from the author.
