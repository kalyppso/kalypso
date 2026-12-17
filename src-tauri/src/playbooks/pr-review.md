---
name: pr-review
description: Review a pull request: read the diff, run the tests, write the review
roles:
  reviewer: { agent: reviewer }
phases:
  - id: read
    role: reviewer
    produces: notes.md
    instructions: Read the pull request named in the request and its diff. Note what it changes and anything risky.
  - id: test
    role: reviewer
    instructions: Check out the pull request's branch and run its tests. Report what passed and what failed.
  - id: review
    role: reviewer
    instructions: Write the review as comments on the pull request, with gh-api. Point at lines, say why, suggest a fix.
---
Be specific and kind. Separate blocking issues from suggestions.
