// The harness's instruments, run in the page before the app
// (Page.addScriptToEvaluateOnNewDocument, ahead of fixture-gen.js), top
// frame only. Exposes `window.__perf`, which scripts/perf/run.ts drives.
//
// "After the frame" is a task posted from a requestAnimationFrame callback:
// it runs once the frame that callback belongs to was produced, which is the
// first moment the change it waited for is on screen.

(() => {
  if (window.top !== window) return;

  const now = () => performance.now();
  const afterFrame = (cb) =>
    requestAnimationFrame(() => {
      const ch = new MessageChannel();
      ch.port1.onmessage = () => cb(now());
      ch.port2.postMessage(0);
    });

  const ROW = '[role="option"][data-row-id]';
  const CURSOR = '[data-cursor="true"]';
  const enc = new TextEncoder();

  const P = {
    longtasks: [],
    paints: {},
    commits: 0,
    renders: 0,
    counting: false,
    commitsAtCount: 0,
    lastCommitAt: 0,
    onCommit: null,
    calls: { inflight: 0, started: 0, lastEnd: 0, log: null, fixtureMs: 0, computeMs: 0, computeLog: [], open: new Map() },
    list: null,
    orderOf: null,
    order: [],
    firstRowDom: null,
    firstRowPaint: null,
    formatters: 0,
    formattersAtFirstRow: null,
    bootstrapAt: null,
    shellPaint: null,
    backend: null,
    m: null,
  };
  window.__perf = P;

  // Long tasks and paint entries, buffered from the navigation on.
  try {
    new PerformanceObserver((l) => {
      for (const e of l.getEntries()) P.longtasks.push([e.startTime, e.duration]);
    }).observe({ type: "longtask", buffered: true });
  } catch {
    P.longtasks = null;
  }
  new PerformanceObserver((l) => {
    for (const e of l.getEntries()) P.paints[e.name] = e.startTime;
  }).observe({ type: "paint", buffered: true });

  // React's DevTools hook: react-dom registers with it and reports every
  // commit, production builds included. A render is a function, class or
  // forwardRef fiber that mounted or did work in the commit; subtrees the
  // commit did not touch (the child is the alternate's child) are skipped.
  const KINDS = new Set([0, 1, 11, 15]);
  function rendered(fiber) {
    let n = 0;
    const stack = [fiber];
    while (stack.length) {
      const f = stack.pop();
      const alt = f.alternate;
      if (KINDS.has(f.tag) && (alt === null || (f.flags & 1) !== 0)) n++;
      let c = f.child;
      if (c !== null && !(alt !== null && alt.child === c)) {
        while (c !== null) {
          stack.push(c);
          c = c.sibling;
        }
      }
    }
    return n;
  }
  window.__REACT_DEVTOOLS_GLOBAL_HOOK__ = {
    renderers: new Map(),
    supportsFiber: true,
    isDisabled: false,
    inject(renderer) {
      const id = this.renderers.size + 1;
      this.renderers.set(id, renderer);
      return id;
    },
    checkDCE() {},
    onScheduleFiberRoot() {},
    onCommitFiberUnmount() {},
    onPostCommitFiberRoot() {},
    onCommitFiberRoot(_id, root) {
      P.commits++;
      P.lastCommitAt = now();
      if (P.counting) P.renders += rendered(root.current);
      if (P.onCommit) P.onCommit();
    },
  };

  // The fixture backend's invokes: in flight, the inbox listing the app last
  // received (the order j and k walk), and in counting mode each answer's
  // command and JSON size, which stands in for the bytes over the IPC.
  const observer = {
    start(cmd) {
      P.calls.inflight++;
      P.calls.started++;
      const open = P.calls.open.get(cmd) ?? [];
      open.push(now());
      P.calls.open.set(cmd, open);
    },
    end(cmd, result) {
      const t = now();
      P.calls.inflight--;
      P.calls.lastEnd = t;
      const began = P.calls.open.get(cmd)?.shift();
      if (began !== undefined) P.calls.fixtureMs += t - began;
      if (cmd === "list_messages" && result && result.account === "work" && result.mailbox === "inbox" && Array.isArray(result.rows)) {
        P.list = result;
      }
      if (P.calls.log) {
        let bytes = 0;
        try {
          const s = JSON.stringify(result);
          bytes = s === undefined ? 0 : enc.encode(s).length;
        } catch {
          bytes = -1;
        }
        P.calls.log.push([cmd, bytes]);
      }
    },
  };
  // The fixture's own synchronous work on each answer (the generated inbox's
  // listing above all), which the app's startup time leaves out, and when the
  // bootstrap event reached the app.
  observer.computed = (_cmd, ms) => {
    P.calls.computeMs += ms;
    P.calls.computeLog.push([now() - ms, ms]);
  };
  observer.event = (type) => {
    if (type === "rebootstrapped" && P.bootstrapAt === null) P.bootstrapAt = now();
  };
  P.attach = (backend) => {
    P.backend = backend;
    backend.mock.callObserver = observer;
  };

  /** The row ids of the inbox in list order: a conversation is its latest member's row. */
  P.rowOrder = () => {
    if (P.orderOf !== P.list) {
      P.orderOf = P.list;
      P.order = (P.list?.rows ?? []).map((r) => String(r.latest ? r.latest.id : r.id));
    }
    return P.order;
  };

  // Date formatters built: each `Intl.DateTimeFormat` and each Date
  // `toLocale*String` call, which builds one when given a locale or options.
  {
    const DTF = Intl.DateTimeFormat;
    Intl.DateTimeFormat = new Proxy(DTF, {
      construct(t, a, nt) {
        P.formatters++;
        return Reflect.construct(t, a, nt);
      },
      apply(t, self, a) {
        P.formatters++;
        return Reflect.apply(t, self, a);
      },
    });
    for (const k of ["toLocaleString", "toLocaleDateString", "toLocaleTimeString"]) {
      const orig = Date.prototype[k];
      Date.prototype[k] = function (...a) {
        P.formatters++;
        return orig.apply(this, a);
      };
    }
  }

  // The shell: the frame that first shows the sidebar, list and reader panes together.
  const PANES = ['[data-pane="sidebar"]', '[data-pane="list"]', '[data-pane="reader"]'];
  const shell = new MutationObserver(() => {
    if (!PANES.every((s) => document.querySelector(s))) return;
    shell.disconnect();
    afterFrame((t) => (P.shellPaint = t));
  });
  shell.observe(document, { childList: true, subtree: true });

  // The first message row in the DOM, and the frame that shows it.
  const firstRow = new MutationObserver((recs) => {
    for (const r of recs) {
      for (const n of r.addedNodes) {
        if (n.nodeType !== 1) continue;
        if (n.matches(ROW) || n.querySelector(ROW)) {
          firstRow.disconnect();
          P.firstRowDom = now();
          P.formattersAtFirstRow = P.formatters;
          afterFrame((t) => (P.firstRowPaint = t));
          return;
        }
      }
    }
  });
  firstRow.observe(document, { childList: true, subtree: true });

  const lt = (from, to) => {
    const xs = (P.longtasks ?? []).filter(([s]) => s >= from && s < to);
    return { count: xs.length, total: xs.reduce((a, [, d]) => a + d, 0), blocking: xs.reduce((a, [, d]) => a + Math.max(0, d - 50), 0) };
  };
  P.longtasksBetween = lt;

  /**
   * Resolves once the first row is painted, no invoke is in flight and no
   * long task ran for `quietMs`: interactive is the later of the first row's
   * frame and the end of the last long task before that quiet window.
   */
  P.waitStartup = (quietMs, timeoutMs) =>
    new Promise((resolve, reject) => {
      const t0 = now();
      const tick = () => {
        const t = now();
        if (P.firstRowPaint !== null && P.calls.inflight === 0) {
          const lastEnd = (P.longtasks ?? []).reduce((m, [s, d]) => Math.max(m, s + d), 0);
          const interactive = Math.max(lastEnd, P.firstRowPaint, P.calls.lastEnd);
          if (t - interactive >= quietMs) {
            const marks = Object.fromEntries(performance.getEntriesByType("mark").map((e) => [e.name, e.startTime]));
            return resolve({
              fixtureStart: marks["perf:fixture-start"] ?? null,
              fixtureReady: marks["perf:fixture-ready"] ?? null,
              fcp: P.paints["first-contentful-paint"] ?? null,
              firstRowDom: P.firstRowDom,
              firstRowPaint: P.firstRowPaint,
              interactive,
              longtasks: P.longtasks === null ? null : lt(0, interactive),
              commits: P.commits,
              fixtureInvokeMs: P.calls.fixtureMs,
              fixtureComputeMs: P.calls.computeLog.reduce((a, [s, d]) => (s < interactive ? a + d : a), 0),
              bootstrapAt: P.bootstrapAt,
              shellPaint: P.shellPaint,
              formatters: P.formattersAtFirstRow,
              rows: P.list?.rows.length ?? null,
            });
          }
        }
        if (t - t0 > timeoutMs) {
          return reject(
            new Error(
              `startup did not settle in ${timeoutMs} ms: first row painted ${P.firstRowPaint}, invokes in flight ${P.calls.inflight}, ` +
                `list rows ${P.list?.rows.length ?? "none"}, commits ${P.commits}`,
            ),
          );
        }
        setTimeout(tick, 50);
      };
      tick();
    });

  const readerFrame = () => document.getElementById("mp-reader-scroll")?.querySelector('iframe[data-slot="reader-frame"]') ?? null;

  /**
   * Arms the watch for the next key press: `steps` rows down (negative: up)
   * from the cursor, or `to` "first" or "last". Settles when the cursor row
   * is the target in a painted frame and, with `reader`, when the reader's
   * frame for the target's subject loaded and was painted visible.
   */
  P.arm = (o) => {
    const order = P.rowOrder();
    const cur = document.querySelector(`${ROW}${CURSOR}`);
    const curId = cur?.getAttribute("data-row-id") ?? null;
    let target;
    if (o.to === "first") target = order[0];
    else if (o.to === "last") target = order[order.length - 1];
    else {
      const i = curId === null ? -1 : order.indexOf(curId);
      target = order[Math.max(0, Math.min(order.length - 1, i + o.steps))];
    }
    const subject = window.__perfSubjects?.[target] ?? null;
    const frameAt = readerFrame();
    const m = { o, target, subject, from: curId, seen: curId, keyFirst: null, keyLast: null, keys: 0, cursorDom: null, cursorFrame: null, readerLoad: null, readerShown: null };
    let resolve;
    m.done = new Promise((r) => (resolve = r));
    const finish = () => {
      if (m.cursorFrame !== null && (!o.reader || m.readerShown !== null)) resolve();
    };
    const onKey = (e) => {
      if (m.keyFirst === null) m.keyFirst = e.timeStamp;
      m.keyLast = e.timeStamp;
      m.keys++;
    };
    // Each frame's title when it last loaded after this arm: the reader reuses
    // one frame from message to message, so a load counts for the target only
    // when the frame named the target's subject as it loaded, and without a
    // subject to check, only on a frame other than the one shown at the arm.
    const loaded = new WeakMap();
    const tryReader = () => {
      if (!o.reader || m.cursorDom === null || m.readerLoad !== null) return;
      const f = readerFrame();
      if (!f || !loaded.has(f)) return;
      if (subject === null ? f === frameAt : !loaded.get(f).endsWith(`: ${subject}`) || !f.title.endsWith(`: ${subject}`)) return;
      m.readerLoad = now();
      const shown = () => !f.classList.contains("invisible");
      const paint = () =>
        afterFrame((t) => {
          m.readerShown = t;
          finish();
        });
      if (shown()) paint();
      else {
        const fo = new MutationObserver(() => {
          if (shown()) {
            fo.disconnect();
            paint();
          }
        });
        fo.observe(f, { attributes: true, attributeFilter: ["class"] });
        m.cleanups.push(() => fo.disconnect());
      }
    };
    const onLoad = (e) => {
      const f = e.target;
      if (f instanceof HTMLIFrameElement && f.dataset.slot === "reader-frame") {
        loaded.set(f, f.title);
        tryReader();
      }
    };
    const check = (el) => {
      if (m.cursorDom !== null || !el.hasAttribute("data-row-id") || el.getAttribute("data-cursor") !== "true") return;
      m.seen = el.getAttribute("data-row-id");
      if (m.seen !== target) return;
      m.cursorDom = now();
      afterFrame((t) => {
        m.cursorFrame = t;
        tryReader();
        finish();
      });
    };
    const mo = new MutationObserver((recs) => {
      for (const r of recs) {
        if (r.type === "attributes") check(r.target);
        else
          for (const n of r.addedNodes) {
            if (n.nodeType !== 1) continue;
            if (n.matches(CURSOR)) check(n);
            else {
              const c = n.querySelector(CURSOR);
              if (c) check(c);
            }
          }
      }
    });
    mo.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["data-cursor"] });
    window.addEventListener("keydown", onKey, true);
    document.addEventListener("load", onLoad, true);
    m.cleanups = [() => mo.disconnect(), () => window.removeEventListener("keydown", onKey, true), () => document.removeEventListener("load", onLoad, true)];
    P.m = m;
    return { target, from: curId, subject, already: curId === target, rows: order.length };
  };

  /** The armed watch's timestamps, once it settled or after `timeoutMs`. */
  P.wait = async (timeoutMs) => {
    const m = P.m;
    let timer;
    const timedOut = await Promise.race([m.done.then(() => false), new Promise((r) => (timer = setTimeout(() => r(true), timeoutMs)))]);
    clearTimeout(timer);
    for (const c of m.cleanups) c();
    P.m = null;
    const { keyFirst, keyLast, keys, cursorDom, cursorFrame, readerLoad, readerShown, target, seen, from } = m;
    return { timedOut, keyFirst, keyLast, keys, cursorDom, cursorFrame, readerLoad, readerShown, target, seen, from };
  };

  /** Resolves once no invoke is in flight across two painted frames: the move's trailing work is done. */
  P.settle = () =>
    new Promise((resolve) => {
      const tick = () => {
        if (P.calls.inflight !== 0) return void setTimeout(tick, 5);
        afterFrame(() => afterFrame(() => (P.calls.inflight === 0 ? resolve() : tick())));
      };
      tick();
    });

  /** Counting mode: renders per commit and each invoke's answer size; off returns what it counted. */
  P.count = (on) => {
    if (on) {
      P.counting = true;
      P.renders = 0;
      P.commitsAtCount = P.commits;
      P.fixtureMsAtCount = P.calls.fixtureMs;
      P.calls.log = [];
      return null;
    }
    const out = { commits: P.commits - P.commitsAtCount, renders: P.renders, calls: P.calls.log, fixtureMs: P.calls.fixtureMs - P.fixtureMsAtCount };
    P.counting = false;
    P.calls.log = null;
    return out;
  };

  /**
   * One change made elsewhere, as another client or the server would, of
   * `kind`: `read` flips `seen` and `star` flips `flagged` on the inbox row
   * below the cursor (above it on the last row); `out` moves that row to the
   * archive and `in` moves the last row `out` moved back; `new` delivers a
   * new unread reply on top of that row's conversation, one second after it,
   * so the conversation keeps its place. The fixture changes first, then the
   * daemon's events go out: the `list.patch` of the inbox
   * (MP_PERF_LIST_PATCH), the `conversation.patch` of the touched
   * conversation (MP_PERF_CONV_PATCH), both computed before the clock starts,
   * then the counts' `state.invalidate`. Resolves at the frame after the DOM
   * shows the change (the row's `aria-label` differs from before, or for
   * `out` the row left, for `in` and `new` the row named by the moved or new
   * id is there) and the sidebar's inbox, when shown, names the fixture's new
   * unread count. Called again on the same page, `read` and `star` flip the
   * same row back. Counts in counting mode are taken at that frame.
   */
  P.invalidate = (timeoutMs, kind = "read") =>
    new Promise((resolve, reject) => {
      const shift = P.backend.mock.rowShift ?? 0;
      const rows = P.backend.mock.rows.work;
      const inbox = rows.inbox;
      let rowId;
      let row;
      if (kind === "in") {
        row = P.movedOut?.pop();
        if (!row) return reject(new Error("invalidate: no row moved out to move back in"));
        rowId = String(row.id + shift);
      } else {
        const order = P.rowOrder();
        const curId = document.querySelector(`${ROW}${CURSOR}`)?.getAttribute("data-row-id") ?? null;
        const ci = curId === null ? 0 : order.indexOf(curId);
        rowId = order[ci + 1 < order.length ? ci + 1 : ci - 1];
        if (rowId === undefined || rowId === curId || !document.querySelector(`${ROW}[data-row-id="${rowId}"]`)) {
          return reject(new Error(`invalidate: no row beside the cursor (${curId}) on screen`));
        }
        row = inbox.find((r) => String(r.id + shift) === rowId);
        if (!row) return reject(new Error(`invalidate: row ${rowId} is not in the fixture's inbox`));
      }
      const threadOf = (r) => P.backend.mock.threads[r.message_id] ?? r.message_id;
      const tid = threadOf(row);
      const before = document.querySelector(`${ROW}[data-row-id="${rowId}"]`)?.getAttribute("aria-label") ?? null;
      let watched = rowId;
      let shownWhen;
      let listOps;
      if (kind === "read" || kind === "star") {
        // A new flags object: the app may hold the old one from its last listing.
        row.flags = kind === "read" ? { ...row.flags, seen: !row.flags.seen } : { ...row.flags, flagged: !row.flags.flagged };
        shownWhen = (label) => label !== null && label !== before;
        listOps = [{ op: "update", row: leanRow(row, shift) }];
      } else if (kind === "out") {
        inbox.splice(inbox.indexOf(row), 1);
        (rows.archive ??= []).unshift(row);
        (P.movedOut ??= []).push(row);
        shownWhen = (label) => label === null;
        listOps = [{ op: "remove", id: row.id + shift }];
      } else if (kind === "in") {
        rows.archive.splice(rows.archive.indexOf(row), 1);
        inbox.splice(placeIn(inbox, row), 0, row);
        shownWhen = (label) => label !== null;
        listOps = [{ op: "insert", row: leanRow(row, shift) }];
      } else if (kind === "new") {
        const id = window.__perfNextId++;
        const local = `perf-${id}`;
        const at = new Date(Date.parse(`${row.date_sort}Z`) + 1000);
        const reply = {
          ...row,
          id,
          uid: id,
          message_id: `<${local}@fixture.example>`,
          subject: row.subject.startsWith("Re: ") ? row.subject : `Re: ${row.subject}`,
          date_sort: at.toISOString().slice(0, 19),
          flags: { seen: false, answered: false, forwarded: false, flagged: false },
          has_attachments: false,
          selector: `mp://work/inbox/${local}@fixture.example`,
        };
        delete reply.attachments;
        P.backend.mock.threads[reply.message_id] = tid;
        P.backend.mock.threads[row.message_id] = tid;
        inbox.splice(placeIn(inbox, reply), 0, reply);
        watched = String(id + shift);
        shownWhen = (label) => label !== null;
        listOps = [{ op: "insert", row: leanRow(reply, shift) }];
      } else {
        return reject(new Error(`invalidate: unknown kind ${kind}`));
      }
      const rowEl = () => document.querySelector(`${ROW}[data-row-id="${watched}"]`);
      const unread = inbox.reduce((n, r) => n + (r.flags.seen ? 0 : 1), 0);
      const box = () => document.querySelector('[data-mailbox="work/inbox"]');
      const boxLabel = box()?.getAttribute("aria-label") ?? null;
      const wantBox = boxLabel === null ? null : `${unread} unread of `;
      const state = () => {
        const label = rowEl()?.getAttribute("aria-label") ?? null;
        const b = box()?.getAttribute("aria-label") ?? null;
        return { row: shownWhen(label), box: wantBox === null || (b !== null && b.includes(wantBox)), label, boxLabel: b };
      };
      // The touched conversation as the daemon's listing now has it, or gone.
      let convOps = null;
      if (window.__mpPerf?.convPatch) {
        const listed = P.backend.conversationListing("work", "inbox").rows.filter((r) => r.thread_id === tid);
        convOps = [listed.length === 0 ? { op: "remove", thread_id: tid } : { op: "set", thread_id: tid, rows: listed }];
      }
      // The patches' own JSON size: what the change costs over the event channel.
      let eventBytes = 0;
      const send = (type, payload) => {
        eventBytes += enc.encode(JSON.stringify(payload)).length;
        P.backend.emitEnvelope(type, payload);
      };
      const t0 = now();
      const commits0 = P.commits;
      const started0 = P.calls.started;
      let shown = null;
      let timer;
      const mo = new MutationObserver(() => {
        if (shown !== null) return;
        const s = state();
        if (!s.row || !s.box) return;
        shown = now();
        mo.disconnect();
        afterFrame((t) => {
          clearTimeout(timer);
          resolve({
            timedOut: false,
            kind,
            ms: t - t0,
            domMs: shown - t0,
            commits: P.commits - commits0,
            renders: P.renders,
            started: P.calls.started - started0,
            calls: P.calls.log ? P.calls.log.slice() : [],
            eventBytes,
            rowId: watched,
            seen: row.flags.seen,
            unread,
          });
        });
      });
      mo.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["aria-label"] });
      timer = setTimeout(() => {
        mo.disconnect();
        const s = state();
        resolve({
          timedOut: true,
          kind,
          rowId: watched,
          seen: row.flags.seen,
          unread,
          started: P.calls.started - started0,
          commits: P.commits - commits0,
          detail: `${kind} of row ${watched}: label ${s.row ? "as wanted" : `not as wanted (${JSON.stringify(s.label)})`}; sidebar ${s.box ? "shows" : "lacks"} "${wantBox}" (${JSON.stringify(s.boxLabel)})`,
        });
      }, timeoutMs);
      if (window.__mpPerf?.listPatch) send("list.patch", { account: "work", mailbox: "inbox", total: inbox.length, ops: listOps });
      if (convOps) send("conversation.patch", { account: "work", mailbox: "inbox", ops: convOps });
      P.backend.emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } });
    });

  /** Where `row` goes in the fixture's inbox, which lists newest first. */
  function placeIn(inbox, row) {
    const at = inbox.findIndex((r) => r.date_sort < row.date_sort || (r.date_sort === row.date_sort && r.id < row.id));
    return at < 0 ? inbox.length : at;
  }

  /** A fixture row as a `list.patch` carries it (`ListRow`): its `false` flags and pane-only fields left out. */
  function leanRow(row, shift) {
    const flags = {};
    for (const [k, v] of Object.entries(row.flags)) if (v) flags[k] = true;
    return {
      date_display: row.date_display,
      flags,
      from: row.from,
      ...(row.has_attachments ? { has_attachments: true } : {}),
      id: row.id + shift,
      ...(row.is_invite ? { is_invite: true } : {}),
      key: row.selector.slice(row.selector.lastIndexOf("/") + 1),
      ord: [Date.parse(`${row.date_sort}Z`) / 1000, row.id + shift],
      subject: row.subject,
      to: row.to,
    };
  }

  P.domNodes = () => document.getElementsByTagName("*").length;
  // The joint session history, which a navigation of the reader's frame grows.
  P.historyLength = () => history.length;
})();
