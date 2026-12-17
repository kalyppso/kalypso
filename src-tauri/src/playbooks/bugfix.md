---
name: bugfix
description: Fix a bug: reproduce it, prove it with a failing test, fix it, verify
roles:
  coder: { agent: coder }
  reviewer: { agent: reviewer }
phases:
  - id: reproduce
    role: coder
    produces: repro.md
    instructions: Reproduce the bug. Write down the exact steps and what happens.
  - id: failing-test
    role: coder
    instructions: Add a test that fails because of the bug. Don't fix it yet.
  - id: fix
    role: coder
    instructions: Fix the bug so the new test passes, without breaking the others.
    gate: { run: "npm test" }
    max_attempts: 3
  - id: verify
    role: reviewer
    gate: { decide: "Is the bug fixed, with a test that would catch it coming back?" }
    on_fail: fix
    max_attempts: 2
  - id: ship
    role: coder
    action: open_pr
---
Keep the fix as small as the bug. Explain the cause in the pull request.
