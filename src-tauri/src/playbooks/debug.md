---
name: debug
description: Debug a problem with evidence: reproduce, investigate, find the root cause, fix, prove
roles:
  debugger: { agent: debugger }
phases:
  - id: reproduce
    role: debugger
    produces: repro.md
    instructions: Reproduce the problem. Write the exact steps and what happens, and save them as repro.sh in your working directory, a script that exits non-zero while the problem is there.
  - id: investigate
    role: debugger
    produces: findings.md
    instructions: Gather evidence with the right tools instead of guessing (network, eBPF and tracing, debuggers, compilers). Write each finding with the command and the output that shows it.
  - id: root-cause
    role: debugger
    produces: cause.md
    instructions: State the root cause and the evidence for it. Say what else could explain it and why the evidence rules it out.
    gate: { decide: "Does the evidence show this root cause, and rule out the others?" }
    on_fail: investigate
    max_attempts: 2
  - id: fix
    role: debugger
    instructions: Fix the root cause with the smallest change, without breaking anything else.
    gate: { run: "sh repro.sh" }
    max_attempts: 3
  - id: prove
    role: debugger
    instructions: Prove the fix with kx-proof run "what it proves" -- COMMAND, using the command that failed before the fix. Add the test suite too when there is one.
  - id: ship
    role: debugger
    action: open_pr
---
Run this in a debug sandbox, so the tools have eBPF, packet capture and ptrace: apply the debugger preset first (kx preset apply debugger) and this playbook uses its agent. Keep the fix as small as the bug. Explain the cause and the evidence in the pull request.
