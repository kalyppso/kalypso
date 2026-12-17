---
name: feature
description: Build a feature from a request, spec first, tests before merge
roles:
  planner: { agent: planner }
  coder: { agent: coder, parallel: 2 }
  reviewer: { agent: reviewer }
phases:
  - id: spec
    role: planner
    produces: spec.md
    instructions: Write a short spec for the request. What it does, what it doesn't, how we'll know it works.
    gate: { approval: human }
  - id: plan
    role: planner
    produces: plan.md
    instructions: Split the approved spec into small tasks that can be built in parallel.
  - id: implement
    role: coder
    foreach: plan.tasks
    instructions: Build your task, with tests. Commit on your branch.
    gate: { run: "npm test" }
    max_attempts: 3
  - id: review
    role: reviewer
    instructions: Review the work on the coders' branches against the spec.
    gate: { decide: "Is this ready to merge with no blocking issues?" }
    on_fail: implement
    max_attempts: 3
  - id: ship
    role: coder
    action: open_pr
---
Small commits. No new dependencies without asking. Ask before touching migrations.
