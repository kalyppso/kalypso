---
name: research
description: Answer a question from sources, with citations
roles:
  researcher: { agent: researcher }
phases:
  - id: question
    role: researcher
    produces: question.md
    instructions: Restate the question precisely, and list what would answer it.
  - id: sources
    role: researcher
    produces: sources.md
    instructions: Find sources that bear on the question. List each with a link and one line on what it says.
  - id: findings
    role: researcher
    produces: findings.md
    instructions: Answer the question from the sources. Cite a source for every claim.
---
Prefer primary sources. Say when sources disagree, and when the answer is unknown.
