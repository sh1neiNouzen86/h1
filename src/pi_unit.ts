// Loaded by h1 into every pi unit. Reports how full the context is, and
// compacts at a turn boundary when h1 asks for it.
import { readFileSync } from "node:fs";
import { buildSessionContext, estimateTokens } from "@earendil-works/pi-coding-agent";

export default async function (pi: any) {
  const dir = process.env.H1_UNIT_DIR;
  if (!dir) return;
  const loadedAt = Date.now();
  const url = process.env.H1_UNIT_URL;
  const authorization = `Bearer ${process.env.H1_UNIT_TOKEN}`;
  // Posts go one at a time, in order, and a failure never reaches a hook.
  // Only the kinds, tool names and short texts below are sent: no message
  // text, arguments or results.
  let chain = Promise.resolve();
  const post = (body: { kind: string; text?: string; tokens?: number; tool?: string }) => {
    if (!url) return;
    chain = chain.then(async () => {
      try {
        await fetch(url, {
          method: "POST",
          headers: { Authorization: authorization, "content-type": "application/json" },
          body: JSON.stringify(body),
        });
      } catch {
        // h1 unreachable; the next post still goes.
      }
    });
  };
  // h1 asks for a compaction over the follow stream; it happens at the
  // next turn boundary. Requests from before this load do not count.
  let compactAsked = false;
  if (url) {
    const stop = new AbortController();
    pi.on("session_shutdown", () => stop.abort());
    void (async () => {
      let since = 0;
      while (!stop.signal.aborted) {
        try {
          const res = await fetch(`${url}/follow?since=${since}`, {
            headers: { Authorization: authorization },
            signal: stop.signal,
          });
          if (res.ok === false) throw new Error(String(res.status));
          const data = await res.json();
          if (stop.signal.aborted) break;
          since = data.last ?? since;
          for (const event of data.events ?? []) {
            if (event.kind === "compact" && event.at_ms >= loadedAt) compactAsked = true;
          }
        } catch {
          if (stop.signal.aborted) break;
          await new Promise((resolve) => setTimeout(resolve, 2_000));
        }
      }
    })();
  }
  // The scope's shared tool servers, if the plan gave this production any. A
  // bare unit runs without pi's own MCP support, which would also load the
  // servers in your mcp.json: h1 calls the granted ones itself, further down.
  const servers = (process.env.H1_MCP ?? "").split(",").filter(Boolean);
  const bare = process.env.H1_BARE === "1";
  for (const name of bare ? [] : servers) {
    pi.registerMcpServer(name, {
      url: `${process.env.H1_MCP_URL}/${name}`,
      headers: { Authorization: `Bearer ${process.env.H1_MCP_TOKEN}` },
      exposure: "direct",
    });
  }
  // pi has no figure after a compaction until a provider reports usage, and
  // some never do. Then count the messages the model is being sent.
  const count = (ctx: any) => {
    const sm = ctx.sessionManager;
    const { messages } = buildSessionContext(sm.getEntries(), sm.getLeafId());
    const system = (ctx.getSystemPrompt?.() ?? "").length / 4;
    return Math.ceil(messages.reduce((n: number, m: any) => n + estimateTokens(m), system));
  };
  let lastTokens: number | undefined;
  const report = (ctx: any) => {
    const tokens = ctx.getContextUsage?.()?.tokens ?? count(ctx);
    if (tokens === lastTokens) return;
    lastTokens = tokens;
    post({ kind: "tokens", tokens });
  };
  // Pinned to the front of the system prompt, which is resent when the message
  // that first carried the objective no longer is.
  pi.on("before_agent_start", (event: any) => {
    const brief = readFileSync(`${dir}/brief`, "utf8");
    return { systemPrompt: `Your objective for this whole session:\n${brief}\n\n${event.systemPrompt}` };
  });
  // While a tool runs the model is silent on purpose.
  pi.on("tool_execution_start", (event: any) => post({ kind: "tool", text: String(event.toolCallId) }));
  pi.on("tool_execution_end", (event: any) =>
    post({ kind: "tool_done", text: String(event.toolCallId), tool: String(event.toolName) }),
  );
  pi.on("agent_start", () => {
    post({ kind: "working" });
  });
  // A reply that fails leaves pi idle at its prompt. Ask again, waiting longer each
  // time (about four minutes in all), so a short provider outage does not cost the
  // unit its session. After that, tell h1 the provider is in trouble.
  const waits = [5, 15, 30, 60, 120];
  let failed: string | undefined;
  let failures = 0;
  // Said as soon as a reply fails: pi may retry for a while before it settles.
  pi.on("agent_end", (event: any) => {
    const last = event.messages.findLast((m: any) => m.role === "assistant");
    failed = last?.stopReason === "error" ? (last.errorMessage ?? "reply failed") : undefined;
    if (failed) post({ kind: "idle", text: `reply failed: ${failed}` });
  });
  pi.on("agent_settled", () => {
    if (!failed) {
      failures = 0;
      post({ kind: "idle" });
      return;
    }
    if (++failures > waits.length) {
      post({ kind: "trouble", text: failed });
    } else {
      setTimeout(
        () => pi.sendUserMessage("That reply did not arrive. Carry on with the next unfinished step."),
        1_000 * waits[failures - 1],
      );
    }
  });
  pi.on("message_end", (_event: any, ctx: any) => report(ctx));
  pi.on("turn_end", (_event: any, ctx: any) => {
    report(ctx);
    if (!compactAsked) return;
    compactAsked = false;
    const brief = readFileSync(`${dir}/brief`, "utf8");
    ctx.compact({
      customInstructions: `The work continues after this. Keep this objective, and list every step already finished:\n${brief}`,
      onComplete: (result: any) => {
        post({ kind: "compacted", text: "ok" });
        report(ctx);
        // The progress goes in the message itself: a provider with a small window
        // (Muse resends at most 15,000 characters) would drop pi's summary.
        pi.sendUserMessage(
          "Your context was compacted. This is the same job, partly done. Do the next " +
            "unfinished step, not the first one, and do not go looking for your task.\n\n" +
            `Your objective:\n${brief}\n\n` +
            `Where you had got to:\n${String(result?.summary ?? "").slice(0, 5000)}`,
        );
      },
      onError: (error: any) =>
        post({ kind: "compacted", text: String(error?.message ?? error).slice(0, 120) }),
    });
  });
  if (!bare) return;
  let id = 0;
  const call = async (server: string, method: string, params: any, signal?: AbortSignal) => {
    const res = await fetch(`${process.env.H1_MCP_URL}/${server}`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${process.env.H1_MCP_TOKEN}`,
        accept: "application/json",
        "content-type": "application/json",
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params }),
      signal,
    });
    if (!res.ok) throw new Error(`${server}: HTTP ${res.status}`);
    const reply = await res.json();
    if (reply.error) throw new Error(`${server}: ${reply.error.message}`);
    return reply.result;
  };
  for (const server of servers) {
    try {
      const soon = AbortSignal.timeout(30_000);
      await call(
        server,
        "initialize",
        { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "h1", version: "1" } },
        soon,
      );
      let cursor: string | undefined;
      for (let page = 0; page < 20; page++) {
        const list = await call(server, "tools/list", cursor ? { cursor } : {}, soon);
        for (const tool of list.tools ?? []) {
          const name = `mcp__${server}__${tool.name}`;
          pi.registerTool({
            name,
            label: name,
            description: tool.description ?? tool.name,
            parameters: tool.inputSchema ?? { type: "object", properties: {} },
            async execute(_callId: string, args: any, signal: AbortSignal) {
              const result = await call(server, "tools/call", { name: tool.name, arguments: args }, signal);
              const content = (result.content ?? []).map((part: any) =>
                part.type === "image"
                  ? part
                  : { type: "text", text: String(part.text ?? JSON.stringify(part)).slice(0, 50_000) },
              );
              if (result.isError) throw new Error(content.map((part: any) => part.text ?? "").join("\n"));
              return { content, details: {} };
            },
          });
        }
        cursor = list.nextCursor;
        if (!cursor) break;
      }
    } catch (error: any) {
      post({ kind: "idle", text: `tools of ${server} not loaded: ${String(error?.message ?? error).slice(0, 80)}` });
    }
  }
}
