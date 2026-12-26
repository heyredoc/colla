---
name: colla
description: Run other coding agents on this computer (Claude Code, Codex, Grok Build, OpenCode, Gemini) and ask a coworker's agent for help, with the colla command. Use when the user wants a second agent on a task, several versions to compare, an answer from a named coworker's agent, or work handed to a coworker or the donation pool.
---

# colla

`colla` manages the agents on this computer and can ask a coworker's agent for help. Both use up someone's quota, so use it only when the user asks for it.

## Agents on this computer

```sh
id=$(colla start codex "the task" --copy)   # prints a number. --copy works in a separate git worktree
colla wait $id --timeout 1800               # wait until it stops
colla peek $id -n 80                        # the last lines of its output
colla diff $id                              # what it changed
colla tell $id "add tests too"              # give it something else to do, then wait again
```

- For a long task, use `colla start codex - < FILE`.
- `colla start claude,codex "the task"` makes one version each and prints one number per line.
- Exit codes of `colla wait`: 0 means it stopped. 3 means it is waiting for an answer, so tell the user what it asks. 124 means time ran out before it finished.
- `colla ls --json` lists the state of every agent.
- When you no longer need it, run `colla close $id`. Changes that were not merged stay on a branch.

## Coworkers' agents

```sh
colla ask @amy "the question" -p PROJECT --wait   # an answer only, no edits
colla do @amy "the task" -p PROJECT --wait        # edits files, once she agrees
colla do @pool "the task" -p PROJECT --wait       # donated quota, no need to wait for anyone
```

- `--wait` waits until it is done and prints the result. Edits arrive on the branch `colla/<number>`, see them with `colla diff '#<number>'`.
- `colla jobs` lists the jobs, `colla show <number>` shows the progress of one.
- `colla say <channel> <text>` posts to a channel that the whole department can read. Show the user the text first.

## Things only the user may decide

Do not run `colla answer`, `colla merge`, `colla approve` or `colla close --drop` for the user. They answer another agent's question, merge changes, let someone else use the user's quota and computer, and throw changes away. When one is needed, say which one and ask the user to click it on the colla screen.
