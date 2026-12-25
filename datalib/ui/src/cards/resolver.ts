// What a chip names, asked once for the whole app (docs/dev/chips.md
// § Resolving). Every surface that draws chips — a document, a grid
// cell — asks here: questions drawn in the same pass go out as one
// request, answers are kept, and a change a person makes drops the keys
// it touched from the cache and tells every surface to draw them again.
//
// A key is dropped rather than updated in place: the answer after an
// edit is whatever the server says next, and an answer to a question
// asked before the edit is dropped when it lands. An answer that moves
// on its own, like a step's status, is revalidated instead: asked again
// with the old one still drawn, and a surface told only if it changed. A
// question already out may have been answered before whatever prompted
// that, so it is asked once more when it lands. A key the server answers
// with nothing is absent: asked again only when revalidated.

export type Listener = (keys: ReadonlySet<string>) => void;

export class Resolver<V> {
  private readonly known = new Map<string, V>();
  /// Keys the last answer named nothing for.
  private readonly absent = new Set<string>();
  /// The batch each key's question went out in, until it lands.
  private readonly inflight = new Map<string, Promise<void>>();
  /// Keys revalidated while their question was out: asked again when it lands.
  private readonly owed = new Set<string>();
  /// Bumped by `dropAnswers`: an answer for an older generation is stale.
  private readonly generation = new Map<string, number>();
  private readonly listeners = new Set<Listener>();
  private next: { keys: string[]; done: Promise<void> } | null = null;

  constructor(
    private readonly fetch: (keys: string[]) => Promise<Map<string, V>>,
    private readonly onError: (e: Error) => void,
  ) {}

  /** The answer for `key`, if there is one yet. */
  get(key: string): V | undefined {
    return this.known.get(key);
  }

  /** Whether the server's last answer named nothing for `key`: a name
   *  of nothing in this library, where `undefined` from `get` may only
   *  mean the question is still out. */
  isAbsent(key: string): boolean {
    return this.absent.has(key);
  }

  /** The answer so far, and the question asked if it has not been: what a
   *  surface calls as it draws, then draws again when told. */
  lookup(key: string): V | undefined {
    this.want(key);
    return this.known.get(key);
  }

  /** Ask about every key that has no answer and no question out, then
   *  wait for all of them. A key whose question failed stays unknown. */
  async ask(keys: Iterable<string>): Promise<void> {
    const asked = [...keys];
    for (const key of asked) this.want(key);
    for (;;) {
      const waits = asked.flatMap((key) => this.inflight.get(key) ?? []);
      if (waits.length === 0) return;
      await Promise.all(waits);
    }
  }

  /** Drop what is known about `keys` and tell every surface; the next
   *  draw asks again. Call it after any edit that changes an answer. */
  dropAnswers(keys: Iterable<string>): void {
    const dropped = new Set<string>();
    for (const key of keys) {
      this.known.delete(key);
      this.absent.delete(key);
      this.inflight.delete(key);
      this.owed.delete(key);
      this.generation.set(key, (this.generation.get(key) ?? 0) + 1);
      dropped.add(key);
    }
    if (dropped.size > 0) this.notify(dropped);
  }

  /** Every key whose answer so far passes `test`. */
  keysWhere(test: (value: V) => boolean): string[] {
    return [...this.known].filter(([, v]) => test(v)).map(([k]) => k);
  }

  /** Ask again about every key that has an answer, absent or not, or a
   *  question out,
   *  keeping each answer until its new one lands; subscribers hear only of
   *  keys whose answer changed, or vanished. */
  revalidate(): void {
    const asked = [...this.known.keys(), ...this.absent, ...this.inflight.keys()];
    for (const key of new Set(asked)) {
      const out = this.inflight.get(key);
      if (!out) this.enqueue(key);
      else if (out !== this.next?.done) this.owed.add(key);
    }
  }

  /** Tell every surface to draw its answers again, though none changed:
   *  something drawn beside them did. */
  redraw(): void {
    if (this.known.size > 0) this.notify(new Set(this.known.keys()));
  }

  /** Be told which keys' answers changed; returns the way to stop. */
  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private want(key: string): void {
    if (!this.known.has(key) && !this.absent.has(key) && !this.inflight.has(key)) {
      this.enqueue(key);
    }
  }

  private enqueue(key: string): void {
    const batch = this.batch();
    batch.keys.push(key);
    this.inflight.set(key, batch.done);
  }

  /// The batch questions join until the current task ends, so one draw
  /// pass is one request.
  private batch(): { keys: string[]; done: Promise<void> } {
    if (this.next) return this.next;
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    const keys: string[] = [];
    const done: Promise<void> = gate.then((): Promise<void> => this.run(keys, done));
    this.next = { keys, done };
    setTimeout(() => {
      this.next = null;
      release();
    }, 0);
    return this.next;
  }

  private async run(keys: string[], done: Promise<void>): Promise<void> {
    const asked = keys.map((k) => this.generation.get(k) ?? 0);
    try {
      const answers = await this.fetch(keys);
      const landed = new Set<string>();
      keys.forEach((key, i) => {
        if ((this.generation.get(key) ?? 0) !== asked[i]) return;
        const before = this.known.get(key);
        const v = answers.get(key);
        if (v === undefined) {
          // Named nothing, or nothing any more: a group removed from the
          // config.
          this.known.delete(key);
          if (!this.absent.has(key)) landed.add(key);
          this.absent.add(key);
          return;
        }
        this.absent.delete(key);
        this.known.set(key, v);
        if (before === undefined || JSON.stringify(before) !== JSON.stringify(v)) landed.add(key);
      });
      if (landed.size > 0) this.notify(landed);
    } catch (e) {
      this.onError(e as Error);
    } finally {
      for (const key of keys) {
        if (this.inflight.get(key) !== done) continue;
        this.inflight.delete(key);
        if (this.owed.delete(key)) this.enqueue(key);
      }
    }
  }

  private notify(keys: ReadonlySet<string>): void {
    for (const listener of this.listeners) listener(keys);
  }
}
