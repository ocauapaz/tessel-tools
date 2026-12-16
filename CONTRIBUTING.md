# Contributing

Thank you for your interest in Tessel Tools.

This repository is published from a private upstream on every update, so a
pull request here is not merged directly: its change is applied upstream and
comes back with the next export, with credit to you. Issues and pull requests
are both welcome.

## Before you open a pull request

```bash
npm install
npm run build:all
npm run typecheck
npm run lint
npm test
```

- Keep one change per pull request, with a test for new behavior.
- A write to Studio or to a file must be validated whole before it is applied,
  and must never overwrite newer state.
- Keep tool results short and bounded.
- Code and comments are in English.

By contributing, you agree that your contribution is licensed under the GNU
Affero General Public License, version 3 or later.
