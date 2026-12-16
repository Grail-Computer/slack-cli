---
name: grail-slack-cli
description: Use this skill whenever a task requires access to Slack.
---

# Grail Slack CLI

Use the native Grail Slack CLI for Slack. Do not use browser/computer automation or the official Codex Slack connector, including as fallbacks. Read the repository README at https://github.com/Grail-Computer/slack-cli when setup or command details are unclear.

## Before using Slack

- Run `slk auth` and verify the reported user and workspace. The default workspace is **Grail Computer**.
- Select a different signed-in workspace only when needed: `slk --workspace "Workspace Name" auth --refresh` or use its team ID.
- Each person uses their own Slack Desktop session and Keychain. Never request, print, copy, or share cookies, tokens, Keychain passwords, or the session cache.

## Reading and searching

Use `slk channels`, `slk dms`, and `slk users` to discover accessible resources. Use `slk read CHANNEL COUNT` for history, `slk read CHANNEL COUNT --threads` to expand replies, and `slk thread CHANNEL_ID THREAD_TS COUNT` for one thread. Use `slk search 'QUERY' COUNT` for workspace search. Access is limited to the authenticated account's Slack permissions.

## Finding people

To message someone the user names, find them first: `slk users --query 'NAME'` returns compact matches (`id`, `name` = Slack handle, `real_name`, `display_name`, `email`, `title`, `deleted`, `is_bot`), likeliest active person first. Match on `real_name`/`display_name`, never on the handle. Never message a deactivated account or bot; if several active people match, ask the user which one. Then `slk send USER_ID ...` opens or reuses the DM. `send` also accepts an exact real name, display name or email, and fails with the candidates when a name is ambiguous.

## Waiting for replies

Use `slk watch` instead of polling with sleep loops. Run it as a background command so its exit wakes you:

```sh
slk watch CHANNEL_ID --thread SENT_TS --since SENT_TS --timeout 110m   # replies to your message
slk watch USER_ID --since SENT_TS --timeout 110m                      # anything new in your DM with them
slk watch CHANNEL --match 'deploy(ed)? (done|failed)' --from USER_ID   # a specific message
```

- Take `SENT_TS` and the DM's `channel` from the `send` output, so replies that arrive before the watch starts still count.
- Your own messages are ignored unless `--include-self`. `--match` is a repeatable, case-insensitive regex and `--from` a repeatable user ID. `--interval` defaults to 30s (minimum 5s).
- Exit 0 means it matched: the messages are printed as JSON, oldest first. Exit 6 means it timed out: rerun with the same `--since`. Exit 1 is another error. Keep the background command's own time limit above `--timeout`. To keep watching after a match, rerun with `--since` set to the last returned `ts`.
- Watching is read-only; replying to what arrives still needs the user's authorization.

## Sending, editing, and files

- Sending, editing, deleting, reacting, and uploading are mutations. Do them only when the user explicitly authorizes the action.
- `slk send` appends the italic Slack footer `Sent by Agent`. Leave it on by default. Only when the user asks for a message without it, add the global `--no-agent-footer` flag to that command (it also applies to upload captions and `slk api chat.postMessage`); do not carry the opt-out over to later messages unless the user says so. Inline literal `\\n` sequences become real line breaks; `--text-file` preserves the file exactly.
- For reliable rich formatting during edits or advanced posts, use `slk api chat.update` or `slk api chat.postMessage` with a params JSON file containing explicit Slack `blocks` rich-text elements. Give link elements a visible `text` label and include the italic footer in the blocks when supplying blocks directly.
- Use `slk upload CHANNEL FILE [CAPTION]` for images and other files. Clipboard content must first be available as a local file; the CLI does not read the macOS clipboard directly.
- `send` output includes `channel`, `ts` and `permalink`; use them to read the message back and to cite it.
- After every successful write, read the message or thread back and verify its timestamp, content, formatting blocks, or file attachment before retrying.

## Setup and failures

Install the release binary or build from this repository as described in the README. Install this skill globally as part of setup with:

```sh
mkdir -p "$HOME/.agents/skills"
cp -R skills/grail-slack-cli "$HOME/.agents/skills/grail-slack-cli"
```

If authentication, permissions, rate limits, or Slack's internal API schema fail, report the concrete CLI error and stop before retrying a mutation. Never substitute another Slack integration.
