# PR Radar

A macOS menu bar app that shows only the GitHub pull requests that need you, on any set of repos.
It can also start a [Claude Code](https://claude.com/claude-code) review of a PR in one click.

![PR Radar, list of PRs to review](docs/screenshot.png)

The interface is in English and French.

## Install

With [Homebrew](https://brew.sh), on macOS 13 or later:

```bash
brew install jbduzan2/tap/pr-radar
pr-radar
```

The app is not signed by Apple, so there is no prebuilt download: Homebrew builds it on your Mac, which takes a few minutes.

To find it in Spotlight, copy it to your Applications folder (do it again after each update):

```bash
ditto "$(brew --prefix)/opt/pr-radar/PR Radar.app" "/Applications/PR Radar.app"
```

PR Radar reads GitHub through the [GitHub CLI](https://cli.github.com), which must be signed in (`gh auth login`).

On the first launch, a panel checks the GitHub connection and lets you pick the repos to follow.
macOS may then ask whether the app can send notifications.

## Tabs

| Tab | What it shows |
|---|---|
| **To review** | PRs you have not reviewed yet, without enough approvals. Those that request your review, or a review from one of your teams, are marked "for you" |
| **Re-review** | A new review is requested, or new commits came in since your review (if you had not approved) |
| **Replies** | Replies and reactions to your comments, and mentions you have not answered |
| **My PRs** | Your open PRs, first those with changes requested, failing CI or unanswered comments |
| **Status** | Where your PRs stand on the way to the merge. For information: no notification, no counter |
| **All waiting** | Every PR of the followed repos without enough approvals |

- The number in the menu bar counts what you have to review and what is addressed to you. A red dot means that one of your PRs needs an action.
- Mark a PR as read to hide it. It comes back when something new happens.

## Settings

Everything is in the ⚙ panel: repos, language, required approvals, check interval, notifications, ignored authors, review app, review prompt, folders of your clones.

To follow a repo that is not in the list, type `owner/repo` in the search field.

The settings are stored in `~/Library/Application Support/dev.pr-radar.app/config.json`. Two of them are only in this file: `clones` (folder of each clone picked by hand) and `review_disallowed_tools` (commands blocked during the reviews opened in a terminal).

## Claude Code reviews

This part is optional. "✦ review" opens Claude Code in your local clone of the repo with the review prompt, in the Claude app, iTerm2 or Terminal. Tick several PRs to start their reviews one after the other, or use ✦ at the top to paste the URL of any PR.

- **In a terminal**, the usual commands that write to GitHub are blocked. This is a safety net, not a guarantee.
- **In the Claude app**, they are not blocked: only the built-in prompt asks not to publish anything. The app is opened through a link that is not documented and may stop working.

Reviews use your own Claude account and count towards its usage.

## Privacy

The app talks only to the GitHub API, with the token of the GitHub CLI, which it does not store. It has no server and no telemetry. A local log is kept in `~/Library/Logs/PR Radar/app.log`.

## Limits

- github.com only, not GitHub Enterprise Server.
- At most 300 open PRs per repo, the most recently updated ones. The app tells you when a repo has more.

## Development

You need [Node.js](https://nodejs.org) 22 or later, [Rust](https://rustup.rs) and the Xcode command line tools (`xcode-select --install`).

```bash
npm ci
npm run tauri dev                                               # app in development mode
npm run check                                                   # TypeScript
cargo test --lib --manifest-path src-tauri/Cargo.toml           # Rust tests (run `npm run build` once before)
cargo run --example dump --manifest-path src-tauri/Cargo.toml   # one check, result as JSON
```

To build the app and install it from the source:

```bash
npm run tauri build
ditto "src-tauri/target/release/bundle/macos/PR Radar.app" "/Applications/PR Radar.app"
```

- `src-tauri/src/radar.rs`: the rules that decide which PR goes in which tab.
- `src-tauri/src/github.rs`: the GitHub queries.
- `src-tauri/prompts/`: the built-in review prompts.
- `src-tauri/vendor/tray-icon`: a copy of [tray-icon](https://github.com/tauri-apps/tray-icon) with one fix, which stops the pointer from lagging.

## License

[MIT](LICENSE). The copy of tray-icon keeps its own licenses (MIT or Apache 2.0).

PR Radar is an independent project, not affiliated with GitHub or Anthropic.
