// React's DevTools hook, installed before react-dom loads (src/test/setup.ts
// imports this module first), so a test can count the components a commit
// rendered, as the perf harness does (scripts/perf/page/probe.js): a
// function, class, forwardRef or simple memo component that mounted or did
// work in the commit; subtrees the commit did not touch are skipped.

type Fiber = {
  tag: number;
  flags: number;
  type: unknown;
  alternate: Fiber | null;
  child: Fiber | null;
  sibling: Fiber | null;
  return: Fiber | null;
};

const KINDS = new Set([0, 1, 11, 15]);
const PERFORMED_WORK = 1;

let counting: Map<string, number> | null = null;

function nameOf(f: Fiber): string {
  const t = f.type as { displayName?: string; name?: string; render?: { displayName?: string; name?: string }; type?: { name?: string } } | null;
  if (!t) return "?";
  return t.displayName || t.name || t.render?.displayName || t.render?.name || t.type?.name || "Anonymous";
}

function rendered(root: Fiber, into: Map<string, number>): void {
  const stack = [root];
  while (stack.length) {
    const f = stack.pop() as Fiber;
    const alt = f.alternate;
    if (KINDS.has(f.tag) && (alt === null || (f.flags & PERFORMED_WORK) !== 0)) {
      const name = nameOf(f);
      into.set(name, (into.get(name) ?? 0) + 1);
    }
    let c = f.child;
    if (c !== null && !(alt !== null && alt.child === c)) {
      while (c !== null) {
        stack.push(c);
        c = c.sibling;
      }
    }
  }
}

const g = globalThis as { __REACT_DEVTOOLS_GLOBAL_HOOK__?: unknown };
g.__REACT_DEVTOOLS_GLOBAL_HOOK__ = {
  renderers: new Map(),
  supportsFiber: true,
  isDisabled: false,
  inject(this: { renderers: Map<number, unknown> }, renderer: unknown) {
    const id = this.renderers.size + 1;
    this.renderers.set(id, renderer);
    return id;
  },
  checkDCE() {},
  onScheduleFiberRoot() {},
  onCommitFiberUnmount() {},
  onPostCommitFiberRoot() {},
  onCommitFiberRoot(_id: number, root: { current: Fiber }) {
    if (counting) rendered(root.current, counting);
  },
};

/** The components rendered while counting, by name, and their total. */
export type Renders = { total: number; by: Record<string, number>; count: (name: string) => number };

/** Start counting renders; the returned function stops and answers what was counted. */
export function countRenders(): () => Renders {
  const into = new Map<string, number>();
  counting = into;
  return () => {
    if (counting === into) counting = null;
    const by = Object.fromEntries([...into.entries()].sort((a, b) => b[1] - a[1]));
    const total = [...into.values()].reduce((a, b) => a + b, 0);
    return { total, by, count: (name) => into.get(name) ?? 0 };
  };
}
