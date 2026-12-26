# colla

[中文](README.md)

One terminal screen for all your coding agents. You see at a glance who has finished and who is waiting for you, and one click answers a question, shows the changes or merges them.

It works for one person. With a hub on the department's Linux computer you can also chat, follow a shared board and ask a coworker's agent for help. The person who does the work provides the quota, and the person who asks provides the project and the skills.

The name is short for collaborate, and also for colleague plus agent.

![The five themes](docs/themes.en.png)

## Try it first

Nothing to install and no account needed:

```sh
./colla demo                          # the terminal screen
./colla demo --web 127.0.0.1:8787     # and the web page, click [Web] at the bottom right for a login link
```

Two simulated agents really edit a small project, stop to ask you something, and then let you compare and merge their work. The coworkers are made up, but the hub, the board, the approvals and the web page are real.

## On your own

Put `colla` somewhere in your `PATH`, such as `~/.local/bin`, then:

```sh
cd your-project
colla
```

The first time, you pick a language, a theme and an animal. After that, click `[New agent]`, write down the task and choose one agent or several.

- **Agents it knows**: Claude Code, Codex, Cursor, Grok Build (Cursor's command is called `grok` since the rename), OpenCode, Gemini, Copilot, Amp and Aider. The ones you have installed show up by themselves, and you can add others in the settings.
- **One task for several agents**: each works in its own git worktree, so they do not get in each other's way. Compare the results side by side and merge the one you like.
- **Home**: every tile is the live screen of one agent. Yellow means it is waiting for you, and its options become buttons.
- **Changes**: a coloured diff. Click a line to comment on it, and the agent gets the file name and the line. A merge with conflicts is undone, and one more click asks the agent to solve them.
- **Quota used up**: the screen says so. With a hub, you can hand the half-finished work and its changes to a coworker's agent.
- **Usage left**: press `Ctrl+B` and Space, then search for "usage". It opens your CLI and shows your own usage with the official command, so no administrator key is needed. Accounts that sign in with a company address work the same way. Available for Cursor, Grok Build, Claude Code, Codex, Gemini and Copilot.
- Your agents keep working after you leave colla or log out. Open `colla` again to continue.

The same from the command line, for scripts:

```sh
colla start claude,codex "fix the UART timeout"   # one version each, prints their numbers
colla ls                                          # their state, --json for programs
colla wait 1 2 && colla diff 1                    # wait until they stop, then see the changes
colla merge 1
colla doctor                                      # checks the setup and explains what to fix
```

To let your agents use colla themselves, run `colla skill --install`. If you use Claude Code, you can also merge the output of `colla hooks` into `~/.claude/settings.json`, which makes its state more exact.

## Language and themes

Press `Ctrl+B` and then `t`, or click `≡` at the top left and search for "theme". The change is immediate, and running agents switch between dark and light too.

- **Languages**: English and Chinese. The first time, colla follows your system language. To change it for one command only, put `COLLA_LANG=en` in front.
- **Themes**: black, white, dark green, dark blue and dark gray, or the colours of your terminal.

The web page has the same choices at the bottom. For an office screen, put them in the address, for example `/wall?lang=en&theme=blue`.

## For a department

### Install (one administrator, once)

You need Podman 4 or later, git and acl. The program runs on x86-64 Linux with glibc 2.17 or later.

```sh
sudo ./deploy/install.sh --dept Firmware --admin louis,amy --lang en
sudo usermod -aG colla amy            # every member, they need to log in again afterwards
colla admin repo uart-fw amy ben      # who may use which repo, both sides of a job must be listed
```

- Separate the names after `--admin` with commas. Two or more are better, so someone can step in when the other is away.
- `--lang` is what people see until they pick a language themselves.
- The web page listens on `https://this-computer:8443` with a self-signed certificate. To use your company's, add `--cert FILE --key FILE` to `/etc/colla/hub.env` and run `systemctl restart colla-hub`.
- Add `--wall` for an extra page, `/wall`, that needs no login. It is meant for a screen in the office and shows only animals, job numbers and states, no names or contents.
- Everyone can see their own usage left with their own login. A key is only needed to show Cursor usage on the web page and add it up for the department: add `--usage-key FILE` (a read-only Cursor Admin API key) and match the accounts with `colla admin email amy amy@example.com`.
- All other settings are explained in `/etc/colla/config.toml`.
- To change any of these options, run `install.sh` again with just the ones you want to replace, for example `sudo ./deploy/install.sh --admin louis,ben`.

### Upgrade

Run the new version's `sudo ./deploy/install.sh` without options. Settings and data stay. Everyone then runs `colla stop` once and opens colla again to switch to the new version. Running agents end first, and you can continue their conversations.

### People who run jobs for coworkers

```sh
colla setup                           # builds the sandbox image, takes a few minutes
colla check                           # tests the isolation, uses about 2 short prompts
```

`colla check` uses your real CLI to make sure that a job from someone else cannot read your login file. Until it passes, no job runs by itself, and jobs that edit files are declined.

Cursor, Grok Build and OpenCode can run jobs for coworkers. If you have several, pick one with, for example, `colla check opencode`. Jobs keep using the version that passed, even after the CLI updates itself. Run the check again to move to the new version.

OpenCode uses the model you have set up yourself. The sandbox only gets the credentials of the provider in use, and only that provider's host is opened.

### Jobs

Add a project once before you send it anywhere: on the People page, click yourself and then `[Add project]`, or run `colla share project uart-fw ~/uart-fw`. Then click `[Send a job]`, or type `/ask @amy question` or `/do @amy task` in a channel.

- **A named person, question only**: runs right away with the project read-only, and the answer appears in the channel.
- **A named person, with edits**: starts once they agree.
- **The pool, `@pool`**: no approval needed. It goes to the open donor with the most jobs left.
- Edits arrive as a new branch, `colla/<number>`, in your repo. The files you are working on are not touched.
- You can add your own skills to a job, or borrow the ones a coworker shares. Borrowed skills can be used but not read.
- What gets handed over is your last commit plus your uncommitted changes. Files that git does not track stay with you.

```sh
colla ask @amy "Where is the RX timeout set?" -p uart-fw --wait
colla do @pool "Make the baud rate a parameter" -p uart-fw -s misra-check
colla jobs                            # lists the jobs, colla show 18 shows one of them
colla approve 18                      # or colla decline 18 REASON
colla donate 5 --from 19 --to 8       # 5 jobs a week, from 7 pm to 8 am
```

### The web page

![The five themes on the web page](docs/web.en.png)

A login link works once. Click `[Web]` on the screen to get one. The page is for looking only, you cannot send or approve jobs there. Your own usage is visible to you alone, everyone else sees the total of the department.

## Mouse and keyboard

Everything can be done with the mouse. `[Buttons]`, green text and underlined text can be clicked.

- Drag or double-click to select, and it is copied when you let go. Wrapped lines are joined again. Right-click to paste.
- If pasting elsewhere gives you nothing, your terminal does not support it. Hold Shift while dragging (Option in iTerm2) to use the terminal's own selection.
- If the program in a pane uses the mouse itself, the mouse goes straight to it.
- To keep colla away from the mouse, write `mouse = false` under `[ui]` in the settings.

For the keyboard, press `Ctrl+B`, let go, and then press:

| Key | What it does |
| --- | --- |
| Space | Find a command, so you need not remember the other keys |
| `c` | New agent |
| `v` | See the changes, merge |
| `n` / `p` | Next / previous agent |
| `x` / `,` | Close the current agent / rename it |
| `z` | Enlarge the agent's screen |
| `[` | Look back at the output |
| `1`–`6` | Switch pages, in the order of the tabs |
| `t` | Language and theme |
| `d` / `w` | Send a job / web login link |
| `q` | Leave, your agents keep working |
| `?` | Full help |

Your own settings go in `~/.config/colla/config.toml`, with the same entries as `deploy/config.example.en.toml`. colla asks the terminal whether it has full colour and falls back to 256 colours. If it gets that wrong, set `COLLA_COLOR=truecolor` or `COLLA_COLOR=256`.

## Animals

There are 26 kinds, with scarves in 6 colours. What yours does shows your state: typing means busy, an exclamation mark means something is waiting for you, sleeping means away. Click it to pat it. Click a person on the People page to pat their animal, give it a snack or wave. On the web page you can also pick the animals up. To keep them still, write `quiet = true` under `[ui]`.

## Security

- **Identity** comes from the Linux account. There are no shared accounts and no extra passwords.
- **Jobs run in a sandbox**: rootless Podman, no network interface, no view of the home folder. The only way out is a relay that lets listed hosts through.
- **The login file** is in the sandbox only while the CLI starts. It is deleted as soon as the CLI produces output, before any command of the job runs. Other processes cannot read the CLI's memory either. `colla check` really tries to steal both and passes only if it fails.
- **A project cannot loosen the sandbox**: settings, hooks, plugins and MCP servers in the repo that would affect the agent are covered up. A result that contains the login file's contents is stopped.
- **The hub stores no code, skills or credentials**. It keeps messages, job titles, job texts and progress, and deletes them after 90 days. Channels and titles on the board are visible to the whole department. The full text of a job is visible to the two people involved.
- **The computer that does the work has the last word**. Even if the hub misbehaves, a job with edits does not run without its owner's approval.
- An agent running inside colla is refused when it uses the `colla` command to approve, answer, merge or discard on your behalf.

What it cannot prevent:

- Anyone with root access can see everything.
- Answers are posted to the channel. Do not send jobs like "paste all of the code".
- The agent has to send the contents to its model service to work, just as it does in everyday use.

## How far it has been tested

During development it ran with the real programs of Claude Code, Codex, Grok Build and OpenCode, but without an account at any of them. A stand-in server on the same computer played the model. So reading the screens, answering questions, the sandbox and the isolation test have all run with the real programs, while logging in for real and the messages about used-up quota follow the documentation and the texts inside the programs. The older Cursor command, `cursor-agent`, has only been tested with a fake that uses the same output format.

That is why everyone runs `colla check` before taking jobs.

## What it cannot do yet

- Jobs do not support git submodules, Git LFS or MCP.
- One computer only. Everyone works on the same Linux machine.
- Cross compilers have to be added to the sandbox: put them in `/srv/tools`, or set your own `image` in the settings.

## Building from source

You need Rust 1.89 or later and a C compiler.

```sh
cargo test
cargo build --release
```

`src/hub` is the central service, `src/node` runs in the background for each person, `src/tui` is the screen and `web/` is the web page.

- **Add a language**: copy `assets/lang/en.po`, translate every `msgstr` (Poedit works), and add the language to `src/lang.rs`. The terminal, the commands, the notifications and the web page all use this file. `cargo test` lists sentences that are not translated.
- **Change a theme**: `src/tui/theme.rs` for the terminal, `web/app.css` for the web page. The tests check that every kind of text in the terminal has enough contrast.
- **Add an animal**: `assets/sprites.txt` holds all the pixel art. Any text editor will do, and the format is explained at the top. The terminal and the web page share it.
- **Let another CLI run jobs for coworkers**: add a file in `src/node/cli/`, following `opencode.rs`.

## Font

The web page uses [Fusion Pixel Font](https://github.com/TakWolf/fusion-pixel-font) under the SIL Open Font License 1.1. The full text is in `web/FONT-LICENSE.txt`.
