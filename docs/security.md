# Security and stored data

ctxgraph keeps a copy of every tool output it trims. This page says what is
stored, where, who can read it, and how to remove it.

## What is stored

Every output that is trimmed (see `[[policy]]` in the configuration; by
default the threshold is 16 KiB) is stored as it is, in plain text:
no paths are excluded, nothing is redacted and nothing expires (design
decision D8). If a tool printed an environment dump, a `.env` file, a
private key or a token in a log line, that text is in the database.

Each stored output also records the session id, the project root, the tool
name, the tool input (for Bash, the command line) and the time.

The code graph lives in the same database. It holds file paths and
content hashes, and for each definition its kind, name, qualified name and
line range; the names used at each line; the declared types of variables,
parameters and fields; and the edges between definitions. It holds no
source text.

The journal added after a compaction (`[journal]` in the configuration) is
not stored. It quotes command lines from Claude Code's own transcript, so a
secret typed into a command can come back into the agent's context.

## Where it is and who can read it

The database is one SQLite file per project root, by default under
`~/.local/share/ctxgraph/projects/` on Linux (platform data directory
elsewhere; `CTXGRAPH_HOME` or `storage.path` move it). `ctxgraph stats`
prints the exact path.

ctxgraph creates the database file with mode `0600` and the directories it
creates with mode `0700`, so only your user can read them. Directories that
already exist keep their permissions. The SQLite journal files next to the
database (`-wal`, `-shm`) get the same mode as the database. Windows uses
the default permissions of your profile directory.

The daemon (`ctxgraph daemon run`, started by hooks unless
`daemon.enabled = false`) receives the payload of every hook call that
has work to do (a trim, deny, outline, graph update or session start), so
it sees the same tool output the hook does; a call that passes through is
answered by the hook alone. On Linux and macOS it listens on a Unix socket
with mode `0600` in a directory with mode `0700` under the state directory;
when that path is too long for a socket, the directory is
`ctxgraph-<hash>` in the temporary directory, and the hook refuses to use
it unless it belongs to the same user as the state directory. Only your
user can connect. On Windows it listens on a named pipe that rejects remote
clients; the pipe's default access lets other local users open it for
reading only, which cannot send a request. A hook forwards to the daemon
only the environment variables configuration reads (`CTXGRAPH_*`,
`CLAUDE_PROJECT_DIR`, `CLAUDE_CONFIG_DIR`), not the rest of its
environment.

Anything that copies your home directory copies the database too: backups,
file sync clients, dotfile repositories, container images built from it.

## Removing data

```sh
ctxgraph purge --source 42        # one stored output
ctxgraph purge --session <id>     # one agent session
ctxgraph purge --this-project     # every output stored for this project root
ctxgraph purge --all              # every output in this project's database
```

`purge` deletes stored outputs only. Deleting the database file removes
everything for that project, the code graph included (`ctxgraph index`
builds it again). SQLite
may leave freed pages in the file until it is rewritten; to be sure deleted
text is gone from disk, delete the file (and its `-wal` and `-shm`
companions).

## Keeping it encrypted

ctxgraph does not encrypt the database. To keep it on encrypted storage,
point it there:

```toml
# ~/.config/ctxgraph/config.toml
[storage]
path = "/mnt/encrypted/ctxgraph/output.sqlite"
```

or set `CTXGRAPH_STORAGE__PATH`, or put everything under an encrypted
directory with `CTXGRAPH_HOME`. Full-disk encryption covers the default
location as well.

## Plugins

Plugins receive output content: a classifier sees every line of the
outputs it classifies, a selector the lines it chooses from, an extractor
the source files of its language. A policy sees each hook call's tool
name, tool input and output size, not the output itself.

A WASM plugin runs in a sandbox and reaches only what its `[[plugins]]`
entry grants in `capabilities`:

- `read:<dir>` and `write:<dir>`: that directory and everything under it,
  read-only or read-write. Nothing outside granted directories exists for
  the plugin.
- `env:<NAME>`: that one environment variable. The hook forwards granted
  variables to the daemon, so the daemon holds them in memory while it
  serves the project.
- `network`: any address the host can reach, and name lookup.

Clocks and random numbers are always available (WASI provides them);
standard input is empty and output is discarded. Each call starts from a
fresh instance, so a plugin keeps nothing between calls, and fuel and
memory limits (`[wasm]`) end a call that runs away.

A plugin granted network access could send the output it receives
anywhere; one granted a directory could read, or with `write` change, any
file in it. Grant only what a plugin needs, and only to plugins you trust.
`ctxgraph plugin check` lists what a plugin asks for against what it is
granted.

A process plugin is a program ctxgraph starts as your user, with your
permissions, in its own directory; nothing sandboxes it and
`capabilities` do not apply. It receives the same content a WASM plugin
of its interface would, its standard error goes to the error log, and it
runs as long as the daemon (or the command that started it). Install
only process plugins you would run yourself. The graphify adapter
(`plugins/graphify/`) reads the project's `graphify-out/graph.json` and
nothing else, and starts no other program.

## Network

ctxgraph makes no network connections. The Claude Code plugin declares no
network hosts.

## Settings changes

`ctxgraph setup` edits a Claude Code settings file and saves a backup of
the original next to ctxgraph's state
(`~/.local/state/ctxgraph/claude-code-backups/` on Linux). The backup holds
the settings file's full content, including anything else you keep there.
