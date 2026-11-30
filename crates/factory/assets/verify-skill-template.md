---
name: verify
description: How to start this app, reach a change on it and capture proof that the change works.
---
# Verifying a change on this app

This is a draft openOrchestra wrote. Complete each section as you learn
the app, replacing the lines marked *(fill in)*. Keep the four section
headings as they are: openOrchestra keeps this file for the next run only
when they are all still here.

## Start the app

- Start the app on the port given in the `port:` line of your `skills`
  input, never on its default port, so two runs don't collide. Nothing sets
  `$PORT` for you: set it yourself (`PORT=<port> <command>`) or pass the
  port the way the app takes it.
- The start command: *(fill in)*
- The variable or flag that sets the port: *(fill in)*
- Any install, build, seed or login step it needs first: *(fill in)*
- Wait until it is up before you go on, for example by polling
  `curl -sf http://127.0.0.1:<port>/` until it answers: *(fill in)*
- Stop it when you are done, and anything else you started with it
  (servers, browsers, recorders): *(fill in)*
- Leave `git status` exactly as you found it: undo any change the install,
  build or run made outside `.harness/` (lockfiles, build or cache folders,
  a capture tool's folder). How to undo them on this app: *(fill in)*

## Reach a change

- Walk to the changed behaviour itself, not the app's first screen: a
  screenshot of the home page proves nothing about a change three screens
  deep.
- How to reach a screen or page from a fresh start (its URL, a route, or
  the clicks): *(fill in)*
- Any test account or data a screen needs: *(fill in)*
- When the base branch runs cheaply, prefer before-and-after proof: the
  same screen on the base branch and on this one.

## Capture proof

- Save every file under `.harness/proof/` in the worktree, and nowhere
  else.
- A screen: a headless browser, for example
  `npx playwright screenshot http://127.0.0.1:<port>/<path> .harness/proof/<name>.png`.
- A flow: a short recorded video, for example with Playwright's video
  recording.
- Give each file a caption that says what it shows.
- Never capture secrets, tokens or personal data, and never paste them
  into a caption.
- What works on this app: *(fill in)*

## Gotchas

