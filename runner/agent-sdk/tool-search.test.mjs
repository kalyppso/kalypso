import assert from "node:assert/strict";
import test from "node:test";
import { metaTools, search, split } from "./tool-search.mjs";

const tool = (name, description, calls = []) => ({
  name,
  description,
  parameters: { type: "object", properties: { key: { type: "string" } } },
  policy: (a) => ({ kind: "mcp", tool: name, content: JSON.stringify(a) }),
  summary: (a) => JSON.stringify(a),
  run: async (a) => { calls.push(a); return `ran ${name}`; },
});

test("small tool sets are sent as they are, large ones on demand", () => {
  const few = [tool("mcp__jira__create_issue", "Create an issue")];
  assert.deepEqual(split(few), { direct: few, deferred: [] });
  const many = Array.from({ length: 60 }, (_, i) => tool(`mcp__s__t${i}`, "A tool that does something useful with a long description."));
  assert.deepEqual(split(many), { direct: [], deferred: many });
});

test("search ranks name matches first and is stable", () => {
  const tools = [
    tool("mcp__jira__get_issue", "Read an issue"),
    tool("mcp__jira__create_issue", "Create an issue in a project"),
    tool("mcp__slack__post", "Post a message, for example about a new issue"),
  ];
  assert.deepEqual(search(tools, "create issue").map((t) => t.name), ["mcp__jira__create_issue", "mcp__jira__get_issue", "mcp__slack__post"]);
  assert.deepEqual(search(tools, "create issue"), search(tools, "create issue"));
  assert.deepEqual(search(tools, "kubernetes"), []);
});

test("use_tool checks and runs the real tool; find_tools lists names when nothing matches", async () => {
  const calls = [];
  const [find, use] = metaTools([tool("mcp__jira__create_issue", "Create an issue", calls)]);
  assert.equal(find.policy({ query: "x" }), null);
  assert.match(await find.run({ query: "create" }), /"name":"mcp__jira__create_issue"/);
  assert.match(await find.run({ query: "deploy" }), /All of them: mcp__jira__create_issue/);
  const args = { name: "mcp__jira__create_issue", arguments: { key: "OPS" } };
  assert.deepEqual(use.policy(args), { kind: "mcp", tool: "mcp__jira__create_issue", content: '{"key":"OPS"}' });
  assert.equal(await use.run(args), "ran mcp__jira__create_issue");
  assert.deepEqual(calls, [{ key: "OPS" }]);
  assert.equal(use.policy({ name: "nope" }), null);
  assert.match(await use.run({ name: "nope" }), /no tool called nope/);
});
