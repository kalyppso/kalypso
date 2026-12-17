---
name: refactor
description: Change structure in small steps, with tests green after each
roles:
  coder: { agent: coder }
  reviewer: { agent: reviewer }
phases:
  - id: map
    role: coder
    produces: usages.md
    instructions: Find every use of the code being changed and list them.
  - id: plan
    role: coder
    produces: plan.md
    instructions: Plan the change as small steps, each one leaving the tests green.
  - id: change
    role: coder
    instructions: Make the changes step by step, running the tests after each.
    gate: { run: "npm test" }
    max_attempts: 3
  - id: review
    role: reviewer
    gate: { decide: "Does the code behave exactly as before, with nothing left half changed?" }
    on_fail: change
    max_attempts: 2
  - id: ship
    role: coder
    action: open_pr
---
No behaviour changes. If a step can't keep the tests green, stop and say why.
