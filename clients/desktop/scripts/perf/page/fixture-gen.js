// Runs in the page before the app (Page.addScriptToEvaluateOnNewDocument),
// after `window.__mpPerf = { scale, seed, daemonDelay, listPatch, convPatch }`: traps the browser preview's
// `window.mpFixture = backend` and replaces the `work/inbox` rows with a
// generated mailbox of `scale` rows, deterministic for a seed, threaded
// through `mock.threads`, with some HTML bodies in `fixtures.html`.
// The perf build is the only bundle that carries the fixture; this file is
// read by scripts/perf/run.ts and never imported by the app.

(() => {
  if (window.top !== window) return;
  const cfg = window.__mpPerf;
  // A returning user, as almost every start is: the prefs remember that the
  // last bootstrap served an account (`Prefs.hadAccounts`), which is what lets
  // the shell draw before the bootstrap. Each page load gets a fresh profile.
  try {
    const key = "mailypoppins.desktop.prefs.v1";
    const prefs = JSON.parse(localStorage.getItem(key) ?? "{}");
    // MP_PERF_FLAT: the inbox as a flat list (scripts/perf/run.ts).
    localStorage.setItem(key, JSON.stringify({ ...prefs, hadAccounts: true, ...(cfg.flat ? { flatListAccounts: ["work"] } : {}) }));
  } catch {
    // No storage: the app starts as on a first run.
  }

  function mulberry32(seed) {
    let a = seed >>> 0;
    return () => {
      a = (a + 0x6d2b79f5) >>> 0;
      let t = a;
      t = Math.imul(t ^ (t >>> 15), t | 1);
      t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  const FIRST = ["Ivana", "Lukas", "Amira", "Jonas", "Chen", "Sofia", "Mateo", "Hannah", "Kenji", "Lea", "Omar", "Clara", "Felix", "Priya", "Noah", "Elif", "Tobias", "Marta", "Yusuf", "Ines", "Daniel", "Mia", "Pavel", "Greta", "Ravi", "Julia", "Henrik", "Aylin", "Marco", "Nora"];
  const LAST = ["Petrova", "Becker", "Haddad", "Schmidt", "Wei", "Rossi", "Garcia", "Keller", "Tanaka", "Fischer", "Nasser", "Weber", "Hofmann", "Sharma", "Wagner", "Yilmaz", "Bauer", "Novak", "Demir", "Costa", "Richter", "Lang", "Dvorak", "Krause", "Iyer", "Brandt", "Larsen", "Kaya", "Conti", "Lindqvist"];
  const DOMAINS = ["example.com", "tum.example", "hines.example", "partner.example", "lists.example.org", "bank.example", "city.example", "studio.example"];
  const TOPICS = ["Quarterly ledger review", "Site visit on Thursday", "Invoice 2026-114", "Draft agenda for the board meeting", "Updated floor plans", "Your order has shipped", "Workshop registration", "Contract amendment for signature", "Weekly status: facade package", "Travel reimbursement", "Paper revision deadline", "Lunch next week?", "Server maintenance window", "Budget 2027 first cut", "Meeting notes from the steering group", "Tender documents for lot 3", "Invitation: research colloquium", "Password expiry notice", "Fire safety concept, revision C", "New comment on your pull request", "Sprint planning", "Conference programme published", "Room booking confirmed", "Reminder: timesheets due", "Photos from the offsite", "Question about the BIM model", "Delivery schedule for the precast elements", "Your monthly statement", "Request for quotation", "Thesis committee availability"];
  const SUFFIX = ["", "", "", " (follow-up)", " for March", " for the Munich project", " v2", " – action needed", " and next steps", ""];
  const WORDS = "the a of to and in for on with by this that we our you please can could next week report draft plan review site model budget meeting schedule attached notes update thanks regards team project contract invoice changes approval".split(" ");
  const DAY = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
  const MON = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

  const pad = (n) => String(n).padStart(2, "0");
  const sortDate = (d) => `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}T${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
  const displayDate = (d) =>
    `${DAY[d.getUTCDay()]}, ${pad(d.getUTCDate())} ${MON[d.getUTCMonth()]} ${d.getUTCFullYear()} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())} +0100`;

  /** `scale` rows, newest first, and the thread of each member of a conversation of several. */
  function generate(scale, seed) {
    const rnd = mulberry32(seed);
    const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
    const sentence = (n) => {
      const w = Array.from({ length: n }, () => pick(WORDS));
      w[0] = w[0][0].toUpperCase() + w[0].slice(1);
      return `${w.join(" ")}.`;
    };
    const people = Array.from({ length: 240 }, (_, i) => {
      const first = FIRST[i % FIRST.length];
      const last = LAST[(i * 7 + Math.floor(i / FIRST.length)) % LAST.length];
      const domain = DOMAINS[(i * 3) % DOMAINS.length];
      return `${first} ${last} <${first.toLowerCase()}.${last.toLowerCase()}@${domain}>`;
    });
    const rows = [];
    const threads = {};
    const html = {};
    const subjects = {};
    // Walk back from a fixed instant, so the dates never depend on the run day.
    let t = Date.UTC(2026, 11, 1, 17, 30, 0);
    let id = 100000;
    let thread = 0;
    // No subject repeats within 60 conversations, so the harness can tell the
    // reader frame of a row from its neighbours' by the frame's title.
    const recent = [];
    while (rows.length < scale) {
      const r = rnd();
      const size = Math.min(scale - rows.length, r < 0.6 ? 1 : r < 0.8 ? 2 : r < 0.9 ? 3 : r < 0.96 ? 4 : 5);
      let topic = pick(TOPICS) + pick(SUFFIX);
      while (recent.includes(topic)) topic = pick(TOPICS) + pick(SUFFIX);
      recent.push(topic);
      if (recent.length > 60) recent.shift();
      const tid = `<perf-thread-${thread++}@fixture.example>`;
      const cast = Array.from({ length: 3 }, () => pick(people));
      // Members newest first: the reply on top, the opening message last.
      for (let k = 0; k < size; k++) {
        t -= Math.floor(rnd() * 90 * 60 * 1000) + 60 * 1000;
        const d = new Date(t);
        const reply = k < size - 1;
        const subject = reply ? `Re: ${topic}` : topic;
        const local = `perf-${id}`;
        const seen = rnd() > 0.15;
        const attach = rnd() < 0.12;
        const body = Array.from({ length: 2 + Math.floor(rnd() * 5) }, () => sentence(8 + Math.floor(rnd() * 14))).join("\n\n");
        const row = {
          id,
          uid: id,
          message_id: `<${local}@fixture.example>`,
          from: cast[k % cast.length],
          to: "me@example.com",
          cc: rnd() < 0.2 ? pick(people) : null,
          reply_to: null,
          bcc: null,
          subject,
          date_sort: sortDate(d),
          date_display: displayDate(d),
          flags: { seen, answered: seen && rnd() < 0.1, forwarded: false, flagged: rnd() < 0.03 },
          has_attachments: attach,
          is_invite: false,
          selector: `mp://work/inbox/${local}@fixture.example`,
          body: `Hi,\n\n${body}\n\n${cast[k % cast.length].split(" ")[0]}\n`,
          ...(attach ? { attachments: [{ name: `document-${id}.pdf`, size: 20000 + Math.floor(rnd() * 900000) }] } : {}),
        };
        if (rnd() < 0.3) {
          const paras = body
            .split("\n\n")
            .map((p) => `<p style="margin:0 0 12px">${p}</p>`)
            .join("");
          html[String(id)] =
            `<!doctype html><html><head><meta charset="utf-8"><style>body{font:14px/1.5 sans-serif;color:#222}td{padding:8px}</style></head>` +
            `<body><table width="100%"><tr><td><h2>${subject}</h2>${paras}</td></tr><tr><td style="font-size:12px;color:#777">Sent from the perf fixture</td></tr></table></body></html>`;
        }
        if (size > 1) threads[row.message_id] = tid;
        subjects[id] = subject;
        rows.push(row);
        id++;
      }
    }
    return { rows, threads, html, subjects };
  }

  let backend;
  Object.defineProperty(window, "mpFixture", {
    configurable: true,
    get: () => backend,
    set(v) {
      backend = v;
      performance.mark("perf:fixture-start");
      const g = generate(cfg.scale, cfg.seed);
      v.mock.rows.work.inbox = g.rows;
      Object.assign(v.mock.threads, g.threads);
      Object.assign(v.fixtures.html, g.html);
      window.__perfSubjects = g.subjects;
      window.__perfNextId = 100000 + cfg.scale + 1000;
      // MP_PERF_DAEMON_DELAY: a daemon that answers late (scripts/perf/run.ts).
      v.mock.daemonDelayMs = cfg.daemonDelay ?? 0;
      // MP_PERF_LIST_PATCH: a daemon that patches every listing change
      // (src/app/listPatch.ts, LIST_PATCH_CAPABILITY).
      if (cfg.listPatch) v.mock.bootstrap.capabilities = [...(v.mock.bootstrap.capabilities ?? []), "list.patch.complete"];
      // MP_PERF_CONV_PATCH: a daemon that patches every conversation listing
      // change (src/app/conversationPatch.ts, CONVERSATION_PATCH_CAPABILITY).
      if (cfg.convPatch) v.mock.bootstrap.capabilities = [...(v.mock.bootstrap.capabilities ?? []), "conversation.patch.complete"];
      if (window.__perf) window.__perf.attach(v);
      performance.mark("perf:fixture-ready");
    },
  });
})();
