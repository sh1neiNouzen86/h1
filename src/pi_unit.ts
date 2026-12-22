// Loaded by h1 into every pi unit. Reports how full the context is, and
// compacts at a turn boundary when h1 asks for it.
import { readFileSync } from "node:fs";
import { buildSessionContext, estimateTokens } from "@earendil-works/pi-coding-agent";

export default function (pi: any) {
  const dir = process.env.H1_UNIT_DIR;
  if (!dir) return;
  const loadedAt = Date.now();
  const url = process.env.H1_UNIT_URL;
  const authorization = `Bearer ${process.env.H1_UNIT_TOKEN}`;
  // Posts go one at a time, in order, and a failure never reaches a hook.
  // Only the kinds and short texts below are sent: no message text,
  // arguments or results.
  let chain = Promise.resolve();
  const post = (body: { kind: string; text?: string; tokens?: number }) => {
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
  // The scope's shared tool servers, if the plan gave this production any.
  for (const name of (process.env.H1_MCP ?? "").split(",").filter(Boolean)) {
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
  pi.on("agent_start", () => {
    post({ kind: "working" });
  });
  // A reply that fails leaves pi idle at its prompt. Ask again twice, then tell
  // h1 the provider is in trouble instead of sitting until the stall limit.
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
    if (++failures > 2) {
      post({ kind: "trouble", text: failed });
    } else {
      setTimeout(
        () => pi.sendUserMessage("That reply did not arrive. Carry on with the next unfinished step."),
        5_000 * failures,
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
}
