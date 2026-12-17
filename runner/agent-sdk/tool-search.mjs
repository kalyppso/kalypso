// On-demand tool definitions (#131 §3): every tool's schema in every request costs tokens on
// every turn. When the MCP tools' schemas are large, they stay out of the request; the model gets
// find_tools, which returns matching definitions into the conversation, and use_tool, which calls
// one. The tool list itself never changes during a run, so cached prefixes survive.

/** Above this much schema (about 2,000 tokens) the MCP tools are loaded on demand. */
export const DEFER_ABOVE = 8000;
const LIMIT = 5;

const spec = (t) => ({ name: t.name, description: t.description, parameters: t.parameters });
const words = (s) => String(s ?? "").toLowerCase().split(/[^a-z0-9]+/).filter((w) => w.length > 1);

/** Split `tools` into those sent with every request and those found on demand. */
export function split(tools, max = DEFER_ABOVE) {
  const size = JSON.stringify(tools.map(spec)).length;
  return size > max ? { direct: [], deferred: tools } : { direct: tools, deferred: [] };
}

/** The deferred tools that best match `query`: name words count three times, description words once. */
export function search(tools, query, limit = LIMIT) {
  const q = words(query);
  return tools
    .map((t, i) => {
      const name = words(t.name);
      const desc = words(t.description);
      const score = q.reduce((n, w) => n + (name.some((x) => x.includes(w)) ? 3 : 0) + (desc.some((x) => x.includes(w)) ? 1 : 0), 0);
      return { t, i, score };
    })
    .filter((m) => m.score > 0)
    .sort((a, b) => b.score - a.score || a.i - b.i) // ties keep the servers' order: the same query, the same answer
    .slice(0, limit)
    .map((m) => m.t);
}

/** find_tools and use_tool over `deferred`, shaped like the runner's own tools. */
export function metaTools(deferred) {
  const byName = new Map(deferred.map((t) => [t.name, t]));
  const target = (a) => byName.get(String(a?.name ?? ""));
  return [
    {
      name: "find_tools",
      description: `Find tools by what they do. You have ${deferred.length} more tools from MCP servers whose definitions aren't loaded; this returns the best matches with their parameters. Then call one with use_tool.`,
      parameters: { type: "object", properties: { query: { type: "string", description: "keywords, for example: create jira issue" } }, required: ["query"] },
      policy: () => null, // reads nothing outside the runner
      summary: (a) => a.query,
      run: async (a) => {
        const found = search(deferred, a.query);
        if (found.length) return JSON.stringify(found.map(spec));
        return `No tool matches "${a.query}". All of them: ${deferred.map((t) => t.name).join(", ")}`;
      },
    },
    {
      name: "use_tool",
      description: "Call a tool you found with find_tools.",
      parameters: {
        type: "object",
        properties: { name: { type: "string" }, arguments: { type: "object", description: "as its parameters describe" } },
        required: ["name"],
      },
      // The tool's own check: rules see the real MCP call.
      policy: (a) => target(a)?.policy(a.arguments ?? {}) ?? null,
      summary: (a) => `${a.name} ${JSON.stringify(a.arguments ?? {})}`,
      run: async (a) => {
        const t = target(a);
        if (!t) return `There is no tool called ${a?.name}. Use find_tools first.`;
        return t.run(a.arguments ?? {});
      },
    },
  ];
}
