const assert = require("node:assert/strict");
const http = require("node:http");
const path = require("node:path");
const test = require("node:test");

const compiledDir = process.env.COMPILED_DIR;
if (!compiledDir) {
  throw new Error("COMPILED_DIR is required");
}

const {
  DEFAULT_SERVICE_URL,
  describeError,
  fetchAgents,
  launchSession,
  normalizeServiceUrl,
  parseToken,
  searchSessions,
  searchUrl,
  setAlias,
  snippetMarkdown,
  syncSources,
  webUrl,
  parseLang,
} = require(path.join(compiledDir, "api.js"));
const { setLang, t } = require(path.join(compiledDir, "i18n.js"));

/** 起一个模拟 agent-session-index 的本机服务；handler 返回 [状态码, 响应体]。 */
async function fakeService(handler) {
  const requests = [];
  const server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      requests.push({ method: req.method, url: req.url, headers: req.headers, body });
      const [status, payload] = handler(req, body, requests.length);
      res.writeHead(status, { "Content-Type": typeof payload === "string" ? "text/html" : "application/json" });
      res.end(typeof payload === "string" ? payload : JSON.stringify(payload));
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    base: `http://127.0.0.1:${server.address().port}`,
    requests,
    close: () => new Promise((r) => server.close(r)),
  };
}

const page = (token) =>
  `<!doctype html><meta name="agent-session-index-token" content="${token}"><title>Agent 会话索引</title>`;

test("normalizeServiceUrl defaults, trims trailing slash and only accepts local http addresses", () => {
  assert.equal(normalizeServiceUrl(""), DEFAULT_SERVICE_URL);
  assert.equal(normalizeServiceUrl("  "), DEFAULT_SERVICE_URL);
  assert.equal(normalizeServiceUrl("http://127.0.0.1:8080/"), "http://127.0.0.1:8080");
  assert.equal(normalizeServiceUrl("http://localhost:7788"), "http://localhost:7788");
  assert.throws(() => normalizeServiceUrl("http://192.168.1.2:7788"), /本机地址/);
  assert.throws(() => normalizeServiceUrl("https://127.0.0.1:7788"), /本机地址/);
  assert.throws(() => normalizeServiceUrl("127.0.0.1:7788"), /本机地址/);
});

test("parseToken reads the token meta and returns null when absent", () => {
  assert.equal(parseToken(page("0a1b2c")), "0a1b2c");
  assert.equal(parseToken("<html></html>"), null);
});

test("searchUrl and webUrl encode query and session key", () => {
  assert.equal(
    searchUrl("http://127.0.0.1:7788", "支付 回调"),
    "http://127.0.0.1:7788/api/sessions?q=%E6%94%AF%E4%BB%98+%E5%9B%9E%E8%B0%83&limit=50",
  );
  assert.equal(
    webUrl("http://127.0.0.1:7788", "claude", "c/1", ""),
    "http://127.0.0.1:7788/#/sessions?s=claude%2Fc%2F1",
  );
  assert.equal(
    webUrl("http://127.0.0.1:7788", "codex", "x", "回调"),
    "http://127.0.0.1:7788/#/sessions?q=%E5%9B%9E%E8%B0%83&s=codex%2Fx",
  );
});

test("searchSessions returns items and total from the service", async () => {
  const svc = await fakeService(() => [
    200,
    {
      total: 1,
      items: [
        {
          meta: { agent: "claude", native_id: "c-1", title: "排查" },
          status: "active",
          snippet: { text: "排查", highlights: [] },
        },
      ],
    },
  ]);
  try {
    const page1 = await searchSessions(svc.base, "排查");
    assert.equal(page1.total, 1);
    assert.equal(page1.items[0].meta.native_id, "c-1");
    assert.equal(svc.requests[0].url, "/api/sessions?q=%E6%8E%92%E6%9F%A5&limit=50");
  } finally {
    await svc.close();
  }
});

test("launchSession reads the token from the home page, sends it without Origin, and retries once on 403", async () => {
  let token = "old";
  const svc = await fakeService((req) => {
    if (req.url === "/") return [200, page(token)];
    if (req.headers["x-agent-session-index-token"] !== "new") {
      token = "new"; // 服务重启后令牌变了
      return [403, { error: "拒绝访问" }];
    }
    return [200, { launched: true, command: "/bin/sh /tmp/x.sh", error: null }];
  });
  try {
    const r = await launchSession(svc.base, "claude", "c/1", false);
    assert.deepEqual(r, { launched: true, command: "/bin/sh /tmp/x.sh", error: null });
    const posts = svc.requests.filter((q) => q.method === "POST");
    assert.equal(posts.length, 2);
    assert.equal(posts[1].url, "/api/sessions/claude/c%2F1/launch");
    assert.deepEqual(JSON.parse(posts[1].body), { dry_run: false, fork: false });
    assert.equal(posts[1].headers.origin, undefined);
  } finally {
    await svc.close();
  }
});

test("launchSession surfaces the service error message", async () => {
  const svc = await fakeService((req) =>
    req.url === "/" ? [200, page("t")] : [409, { error: "Gemini CLI 会话不支持恢复" }],
  );
  try {
    await assert.rejects(launchSession(svc.base, "gemini", "g", true), /Gemini CLI 会话不支持恢复/);
  } finally {
    await svc.close();
  }
});

test("describeError explains a stopped service", async () => {
  const svc = await fakeService(() => [200, {}]);
  const base = svc.base;
  await svc.close();
  const err = await searchSessions(base, "").catch((e) => e);
  assert.match(describeError(err), /服务没有运行/);
  assert.equal(describeError(new Error("其他错误")), "其他错误");
});

test("parse_lang_cases", () => {
  assert.equal(parseLang('<html lang="en" data-theme-setting="system">'), "en");
  assert.equal(parseLang('<html lang="zh-CN" data-theme-setting="system">'), "zh");
  assert.equal(parseLang("<html><head>"), null);
});

test("t_switches_language_and_plural", () => {
  setLang("en");
  assert.equal(t("{n} 条记录", { n: 1 }), "1 record");
  assert.equal(t("{n} 条记录", { n: 3 }), "3 records");
  setLang("zh");
  assert.equal(t("{n} 条记录", { n: 3 }), "3 条记录");
});

test("describe_error_follows_lang", () => {
  const err = Object.assign(new Error("fetch failed"), { cause: { code: "ECONNREFUSED" } });
  setLang("en");
  assert.match(describeError(err), /not running/);
  assert.throws(() => normalizeServiceUrl("http://192.168.1.2:7788"), /local address/);
  setLang("zh");
  assert.match(describeError(err), /没有运行/);
});

test("launch_fork_sends_fork_true_and_retries_once", async () => {
  let token = "old";
  const svc = await fakeService((req, body) => {
    if (req.url === "/") return [200, page(token)];
    if (req.headers["x-agent-session-index-token"] !== "new") {
      token = "new";
      return [403, { error: "拒绝访问" }];
    }
    return [200, { launched: true, command: "/bin/sh /tmp/f.sh", error: null }];
  });
  try {
    const r = await launchSession(svc.base, "codex", "th-1", false, true);
    assert.equal(r.launched, true);
    const posts = svc.requests.filter((q) => q.method === "POST");
    assert.equal(posts.length, 2);
    assert.deepEqual(JSON.parse(posts[0].body), { dry_run: false, fork: true });
    assert.deepEqual(JSON.parse(posts[1].body), { dry_run: false, fork: true });
  } finally {
    await svc.close();
  }
});

test("syncSources waits for the sync with the token and returns per-source results", async () => {
  const last = {
    claude: { agent: "claude", scanned: 3, updated: 2, missing: 0, errors: [] },
    codex: { agent: "codex", scanned: 5, updated: 0, missing: 1, errors: ["读取失败"] },
  };
  const svc = await fakeService((req) => {
    if (req.url === "/") return [200, page("tok")];
    return [200, { running: false, current: null, done: 0, total: 0, last }];
  });
  try {
    const reports = await syncSources(svc.base);
    assert.deepEqual(reports, Object.values(last));
    const post = svc.requests.find((q) => q.method === "POST");
    assert.equal(post.url, "/api/sync");
    assert.deepEqual(JSON.parse(post.body), { wait: true });
    assert.equal(post.headers["x-agent-session-index-token"], "tok");
  } finally {
    await svc.close();
  }
});

test("setAlias sends PUT with the token and returns the saved alias", async () => {
  const svc = await fakeService((req, body) => {
    if (req.url === "/") return [200, page("tok")];
    const alias = JSON.parse(body).alias.trim();
    return [200, { alias: alias || null }];
  });
  try {
    assert.equal(await setAlias(svc.base, "claude", "c/1", "  回复老板  "), "回复老板");
    assert.equal(await setAlias(svc.base, "claude", "c/1", ""), null);
    const put = svc.requests.find((q) => q.method === "PUT");
    assert.equal(put.url, "/api/sessions/claude/c%2F1/alias");
    assert.deepEqual(JSON.parse(put.body), { alias: "  回复老板  " });
    assert.equal(put.headers["x-agent-session-index-token"], "tok");
  } finally {
    await svc.close();
  }
});

test("fetch_agents_reads_service_list", async () => {
  const list = [
    {
      id: "claude",
      name: "Claude Code",
      icon: "claude",
      icon_dark: null,
      deletable: true,
      forkable: true,
      desktop_app: false,
      fork_note: null,
    },
    {
      id: "zcode",
      name: "ZCode",
      icon: "zcode",
      icon_dark: null,
      deletable: false,
      forkable: false,
      desktop_app: true,
      fork_note: "说明",
    },
  ];
  const svc = await fakeService(() => [200, list]);
  try {
    assert.deepEqual(await fetchAgents(svc.base), [
      { id: "claude", name: "Claude Code", forkable: true, desktop_app: false, fork_note: null },
      { id: "zcode", name: "ZCode", forkable: false, desktop_app: true, fork_note: "说明" },
    ]);
    assert.equal(svc.requests[0].url, "/api/agents");
  } finally {
    await svc.close();
  }
});

test("fetch_agents_falls_back_on_old_service", async () => {
  const svc = await fakeService(() => [404, { error: "not found" }]);
  try {
    const agents = await fetchAgents(svc.base);
    assert.equal(agents.length, 5);
    assert.equal(agents[0].name, "Claude Code");
    assert.ok(agents.every((a) => a.fork_note === null && a.forkable === true && a.desktop_app === false));
  } finally {
    await svc.close();
  }
  // 1.1.0 的服务有登记表但没有 forkable：Fork 照常显示。
  const old = await fakeService(() => [
    200,
    [{ id: "claude", name: "Claude Code", icon: "claude", icon_dark: null, deletable: true, fork_note: null }],
  ]);
  try {
    assert.deepEqual(await fetchAgents(old.base), [
      { id: "claude", name: "Claude Code", forkable: true, desktop_app: false, fork_note: null },
    ]);
  } finally {
    await old.close();
  }
});

test("snippet_markdown_bolds_highlights_and_escapes", () => {
  // highlights 按字符(码点)计：表情占一个字符；Markdown 特殊字符原样显示。
  assert.equal(snippetMarkdown({ text: "😀支付_回调 *超时*", highlights: [[1, 3]] }), "😀**支付**\\_回调 \\*超时\\*");
  assert.equal(snippetMarkdown({ text: "没有命中", highlights: [] }), "没有命中");
});
