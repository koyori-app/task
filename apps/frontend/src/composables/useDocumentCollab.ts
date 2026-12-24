/**
 * ドキュメントの共同編集のセッション（docs/dev/design/document-collab.md）。
 *
 * 持ち主は画面を開いてから離れるまでの 1 つのセッション。Y の文書・送信待ち・SSE の接続・
 * awareness（カーソル・名前）を持ち、サーバーとの間で次を行う。
 * - 受信は SSE（`update` / `awareness` / `reset`）、送信は POST
 * - 入力は即時に手元の文書へ入り、送信待ちに貯めて 1 本ずつ送る。送れたら seq を受け取る
 * - 送信待ちが空で seq に欠番が無いときだけ、その瞬間の文書を Markdown にして flush する
 * - epoch が変わった（外部の本文更新）ら、文書を捨てて作り直す
 *
 * 変換（Markdown ⇄ Y の状態）は知らない。`loadCodec` がエディタのチャンクから読む。
 */
import { onBeforeUnmount, onMounted, shallowRef, toValue, watch, type MaybeRefOrGetter } from 'vue';
import {
  Awareness,
  applyAwarenessUpdate,
  encodeAwarenessUpdate,
  removeAwarenessStates,
} from 'y-protocols/awareness';
import * as Y from 'yjs';

import type { components } from '@/generated/api';
import {
  DRIVE_FILE_COLLAB_AWARENESS_PATH,
  DRIVE_FILE_COLLAB_EVENTS_PATH,
  DRIVE_FILE_COLLAB_FLUSH_PATH,
  DRIVE_FILE_COLLAB_PATH,
  DRIVE_FILE_COLLAB_UPDATES_PATH,
  driveFileContentQueryOptions,
  fetchClient,
} from '@/lib/api-vue-query';

type DriveFile = components['schemas']['DriveFileResponse'];
type CollabState = components['schemas']['CollabStateResponse'];

type CollabStatus =
  | 'connecting'
  | 'readonly'
  | 'synced'
  | 'offline'
  | 'forbidden'
  | 'gone'
  | 'too-large'
  | 'outdated';
type SaveState = 'saved' | 'saving' | 'unsaved' | 'quota' | 'body-too-large';
export type CollabUser = { name: string; color: string };
type Participant = CollabUser & { clientId: number; self: boolean };
export type CollabCodec = {
  toInitialState: (markdown: string) => Uint8Array;
  toMarkdown: (doc: Y.Doc) => string;
};

const COLLAB_TIMING = {
  /** 自分か他の人の更新を受け取ってから flush するまで */
  flushDelay: 2000,
  /** 更新が続いても、この間隔で 1 回は flush する */
  flushMax: 10_000,
  /**
   * 他の人の更新だけを flush するときに足す待ち。書いた人の flush が先に済めば、サーバーは本文を
   * 書かずに番号だけを進める。同時に送ると、人数ぶんストレージへ書いてロックを取り合う
   */
  followDelay: 1000,
  /** followDelay に足す揺らぎの幅（受け取った人どうしをずらす） */
  followSpread: 3000,
  /** awareness を送る最短の間隔 */
  awarenessThrottle: 250,
  /** タブが隠れてから SSE を閉じるまで */
  hiddenClose: 60_000,
  /** 送り直しの間隔の上限（1・2・4…秒） */
  retryMax: 30_000,
  /** seq の欠番が埋まらないとき、状態を取り直すまで */
  gapResync: 1000,
};

/** 8 色。利用者 ID のハッシュで選ぶ（同じ人はどの画面でも同じ色） */
const COLORS = [
  '#e5484d',
  '#f76b15',
  '#ffc53d',
  '#30a46c',
  '#12a594',
  '#0090ff',
  '#8e4ec6',
  '#d6409f',
];

function userColor(userId: string): string {
  let hash = 0;
  for (const char of userId) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  return COLORS[hash % COLORS.length]!;
}

export function toBase64(bytes: Uint8Array): string {
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

export function fromBase64(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/**
 * keepalive の本文は同時に送るもの全部で 64 KiB まで（awareness の分を残す）。超えると送る前に
 * reject されるので、超える本文は keepalive を付けずに送る（画面内の遷移なら届く）
 */
export function fitsKeepalive(body: unknown): boolean {
  return new TextEncoder().encode(JSON.stringify(body)).length <= 60 * 1024;
}

/** 手元の変更が自分のものでないことの印（送信待ちに入れない） */
const REMOTE = Symbol('remote');

export type CollabSessionOptions = {
  tenantId: string;
  fileId: string;
  user: { id: string; name: string };
  schemaVersion: number;
  loadCodec: () => Promise<CollabCodec>;
  apiBase?: string;
  createEventSource?: (url: string) => EventSource;
  /** 状態が変わるたびに呼ぶ */
  onChange?: () => void;
  /** flush が本文を書いた（または書き済みを確かめた）ときに呼ぶ。markdown は、より新しい本文が書かれていれば null */
  onFlushed?: (file: DriveFile, markdown: string | null) => void;
  timing?: Partial<typeof COLLAB_TIMING>;
  visibility?: Pick<Document, 'visibilityState' | 'addEventListener' | 'removeEventListener'>;
};

export type CollabSnapshot = {
  status: CollabStatus;
  saveState: SaveState;
  /** 文書を作り直すたびに増える。エディタはこれを key にして作り直す */
  generation: number;
  doc: Y.Doc;
  awareness: Awareness;
  participants: Participant[];
  /** 他の経路で本文が更新され、文書を作り直した */
  reset: boolean;
};

export function createCollabSession(options: CollabSessionOptions) {
  const timing = { ...COLLAB_TIMING, ...options.timing };
  const path = { tenant_id: options.tenantId, id: options.fileId };
  const apiBase = (options.apiBase ?? import.meta.env.VITE_API_BASE ?? '/api').replace(/\/$/, '');
  const visibility = options.visibility ?? (typeof document === 'undefined' ? null : document);
  const user: CollabUser = { name: options.user.name, color: userColor(options.user.id) };

  let codec: CollabCodec | null = null;
  let disposed = false;
  let source: EventSource | null = null;
  let paused = false;

  let epoch: string | null = null;
  /** 欠番の無い最大の seq */
  let contiguous = 0;
  /** `contiguous` より先に受け取った seq */
  const ahead = new Set<number>();
  let flushedSeq = 0;
  let lastOwnSeq = 0;
  let pending: Uint8Array[] = [];
  let sending = false;
  let flushing = false;
  /** 本文に書かれていない分を受け取った時刻。flush の応答が来たら数え直す */
  let unflushedSince: number | null = null;
  /** 最後に 413 で断られた flush。seq 以上が本文に書かれるか、文書を作り直すまで残る */
  let rejected: { seq: number; state: 'quota' | 'body-too-large' } | null = null;
  /** flush のタイマーを張ったときの contiguous（進んだら張り直す） */
  let scheduledSeq = 0;
  // 更新のたびに引き直すと、他の人の入力が続く間の flush の間隔が定まらないので、開いたときに決める
  const followWait = timing.followDelay + Math.random() * timing.followSpread;
  let retryDelay = 1000;

  const timers = {
    flush: undefined as ReturnType<typeof setTimeout> | undefined,
    retry: undefined as ReturnType<typeof setTimeout> | undefined,
    gap: undefined as ReturnType<typeof setTimeout> | undefined,
    awareness: undefined as ReturnType<typeof setTimeout> | undefined,
    hidden: undefined as ReturnType<typeof setTimeout> | undefined,
    reconnect: undefined as ReturnType<typeof setTimeout> | undefined,
  };
  let awarenessSentAt = 0;
  let awarenessDirty = new Set<number>();

  const snapshot: CollabSnapshot = {
    status: 'connecting',
    saveState: 'saved',
    generation: 0,
    doc: new Y.Doc(),
    awareness: null as unknown as Awareness,
    participants: [],
    reset: false,
  };

  function emit() {
    if (!disposed) options.onChange?.();
  }

  function set(partial: Partial<CollabSnapshot>) {
    Object.assign(snapshot, partial);
    emit();
  }

  const stopped = () =>
    disposed ||
    ['readonly', 'forbidden', 'gone', 'too-large', 'outdated'].includes(snapshot.status);

  // ---- 保存の状態 ----

  /** 送信待ちか欠番がある。このときの文書は、手元の seq と食い違うので flush できない */
  const inFlight = () => pending.length > 0 || sending || ahead.size > 0;

  const needsFlush = () =>
    !inFlight() &&
    // 取り直しの前の文書を書かない。取り直しの最後に settle が予約し直す
    !resyncing &&
    contiguous > flushedSeq &&
    !(rejected && rejected.seq >= contiguous) &&
    !!epoch &&
    !!codec &&
    !stopped();

  /**
   * 今の事実から、保存の状態と flush の予約を決め直す。saveState と flush のタイマーを書くのは
   * ここだけで、出来事の届く順序に依らない。事実（送信待ち・seq・413・再送待ち）を変えた所は必ず呼ぶ:
   * 手元の入力、pump と flush の応答、SSE の更新、doResync の最後、offline と再送の発火、newDoc、flushNow
   */
  function settle(delay?: number) {
    if (rejected && flushedSeq >= rejected.seq) rejected = null;
    // 書くものが無いか、今から送るなら、flush の再送は待たない
    if (delay !== undefined || contiguous <= flushedSeq) forgetRetry(retryFlush);

    let saveState: SaveState = 'saving';
    if (!inFlight() && contiguous <= flushedSeq) saveState = 'saved';
    else if (timers.retry !== undefined) saveState = 'unsaved';
    else if (rejected) saveState = rejected.state;
    if (snapshot.saveState !== saveState) set({ saveState });

    // 断られた seq のままの間も送るものが無い。数え続けると、次の更新で全員が待たずに送る
    if (contiguous <= flushedSeq || (rejected && rejected.seq >= contiguous)) unflushedSince = null;
    else unflushedSince ??= performance.now();

    // flush か取り直しの再送を待つ間に予約すると、再送の間隔を空けずに送り続ける
    const retrying = delay === undefined && (retries.has(retryFlush) || retries.has(resync));
    if (!needsFlush() || retrying) {
      clearTimeout(timers.flush);
      timers.flush = undefined;
      return;
    }
    // flush の終わりがもう一度呼ぶ
    if (flushing) return;
    if (delay === undefined && timers.flush !== undefined && scheduledSeq === contiguous) return;
    clearTimeout(timers.flush);
    scheduledSeq = contiguous;
    const elapsed = performance.now() - (unflushedSince ?? performance.now());
    const follow = lastOwnSeq > flushedSeq ? 0 : followWait;
    timers.flush = setTimeout(
      () => {
        timers.flush = undefined;
        void flush();
      },
      delay ??
        Math.min(timing.flushDelay + follow, Math.max(0, timing.flushMax + follow - elapsed)),
    );
  }

  const retryFlush = () => settle(0);

  // ---- 文書と awareness ----

  function refreshParticipants() {
    const self = snapshot.doc.clientID;
    const participants: Participant[] = [];
    for (const [clientId, state] of snapshot.awareness.getStates()) {
      const who = (state as { user?: CollabUser }).user;
      if (who && typeof who.name === 'string') {
        participants.push({ clientId, name: who.name, color: who.color, self: clientId === self });
      }
    }
    set({ participants });
  }

  function newDoc() {
    snapshot.awareness?.destroy();
    snapshot.doc.destroy();
    const doc = new Y.Doc();
    const awareness = new Awareness(doc);
    doc.on('update', (update: Uint8Array, origin: unknown) => {
      if (origin === REMOTE) return;
      pending.push(update);
      settle();
      void pump();
    });
    awareness.on(
      'update',
      (
        { added, updated, removed }: { added: number[]; updated: number[]; removed: number[] },
        origin: unknown,
      ) => {
        if (origin !== 'local') return;
        for (const id of [...added, ...updated, ...removed]) awarenessDirty.add(id);
        scheduleAwareness();
      },
    );
    awareness.on('change', refreshParticipants);
    pending = [];
    // 旧世代の応答は待たない（応答は世代の番号で見分けて捨てる）
    sending = false;
    flushing = false;
    awarenessDirty = new Set();
    epoch = null;
    contiguous = 0;
    ahead.clear();
    flushedSeq = 0;
    lastOwnSeq = 0;
    rejected = null;
    Object.assign(snapshot, {
      doc,
      awareness,
      generation: snapshot.generation + 1,
    });
    // 前の世代の更新の再送は要らない（flush の再送は settle が外す）
    forgetRetry(pump);
    settle();
    awareness.setLocalStateField('user', user);
  }

  function scheduleAwareness() {
    if (timers.awareness !== undefined || !epoch || stopped()) return;
    const wait = Math.max(0, awarenessSentAt + timing.awarenessThrottle - performance.now());
    timers.awareness = setTimeout(() => {
      timers.awareness = undefined;
      void sendAwareness();
    }, wait);
  }

  async function sendAwareness(keepalive = false) {
    // 作り直す前の文書の client は、今の awareness に居ない
    const clients = [...awarenessDirty].filter((id) => snapshot.awareness.meta.has(id));
    awarenessDirty = new Set();
    if (clients.length === 0) return;
    awarenessSentAt = performance.now();
    const update = encodeAwarenessUpdate(snapshot.awareness, clients);
    // 届かなくても受け手が 30 秒で消すので、失敗は捨てる
    await fetchClient
      .POST(DRIVE_FILE_COLLAB_AWARENESS_PATH, {
        params: { path },
        body: { update: toBase64(update) },
        keepalive,
      })
      .catch(() => undefined);
  }

  // ---- seq ----

  function markSeen(seq: number) {
    if (seq <= contiguous) return;
    ahead.add(seq);
    while (ahead.delete(contiguous + 1)) contiguous += 1;
    if (ahead.size > 0 && timers.gap === undefined) {
      timers.gap = setTimeout(() => {
        timers.gap = undefined;
        if (ahead.size > 0) void resync();
      }, timing.gapResync);
    }
  }

  function applyState(collab: CollabState) {
    Y.applyUpdate(snapshot.doc, fromBase64(collab.state), REMOTE);
    contiguous = Math.max(contiguous, collab.seq);
    for (const seq of ahead) if (seq <= contiguous) ahead.delete(seq);
    while (ahead.delete(contiguous + 1)) contiguous += 1;
    flushedSeq = Math.max(flushedSeq, collab.flushed_seq);
  }

  // ---- 失敗 ----

  function fail(status: number) {
    // 止まった後に届いた応答で、止まった理由を上書きしない
    if (stopped()) return;
    const next: CollabStatus =
      status === 403 || status === 400 ? 'forbidden' : status === 413 ? 'too-large' : 'gone';
    closeSource();
    set({ status: next });
  }

  /** 再送の予約。足すだけで、ある失敗の予約が別の失敗の予約を消さない */
  const retries = new Set<() => unknown>();

  /** 別の経路で済んだ操作の再送をやめる */
  function forgetRetry(retry: () => unknown) {
    retries.delete(retry);
    if (retries.size > 0) return;
    clearTimeout(timers.retry);
    timers.retry = undefined;
  }

  /** 操作がサーバーに届いた。SSE の切断・未送信の更新・状態の取り直しが残っていなければ、編集を再開する */
  function recovered(retry: () => unknown) {
    forgetRetry(retry);
    if (stopped() || source?.readyState !== 1) return;
    if (pending.length > 0 || resyncing || retries.has(resync)) return;
    set({ status: 'synced' });
  }

  function offline(retry: () => unknown) {
    // 止まった後に届いた失敗で、エディタを出し直さない
    if (stopped()) return;
    set({ status: snapshot.status === 'connecting' ? 'connecting' : 'offline' });
    retries.add(retry);
    if (timers.retry === undefined) {
      timers.retry = setTimeout(() => {
        timers.retry = undefined;
        const due = [...retries];
        retries.clear();
        for (const run of due) void run();
        settle();
      }, retryDelay);
      retryDelay = Math.min(retryDelay * 2, timing.retryMax);
    }
    settle();
  }

  /** サーバーの一時的な失敗（5xx・429）は、通信の失敗と同じく null にして送り直させる */
  function unavailable<T extends { response: Response }>(result: T): T | null {
    const status = result.response.status;
    return status >= 500 || status === 429 ? null : result;
  }

  // ---- 状態の取得・作成 ----

  async function fetchCollab() {
    return fetchClient
      .GET(DRIVE_FILE_COLLAB_PATH, { params: { path } })
      .then(unavailable)
      .catch(() => null);
  }

  /**
   * 状態が無いので、本文から作って出す。作れなければ null。
   * etag は本文より先に取った GET の JSON のもの。中継（Cloudflare）が ETag ヘッダーを
   * 弱めたり消したりしても変わらず、本文がその後に変わればサーバーが 409 にする
   */
  async function initialize(etag: string): Promise<CollabState | null> {
    const content = await driveFileContentQueryOptions(options.fileId)
      .queryFn({ signal: new AbortController().signal })
      .catch(() => null);
    if (!content || !codec) {
      offline(resync);
      return null;
    }
    const state = codec.toInitialState(content.body);
    const result = await fetchClient
      .POST(DRIVE_FILE_COLLAB_PATH, {
        params: { path },
        body: {
          state: toBase64(state),
          schema: options.schemaVersion,
          etag,
        },
      })
      .then(unavailable)
      .catch(() => null);
    if (!result) {
      offline(resync);
      return null;
    }
    if (result.data) return result.data;
    // 409: 本文が変わった・版が古い。取り直して見分ける
    if (result.response.status === 409) {
      offline(resync);
      return null;
    }
    fail(result.response.status);
    return null;
  }

  let resyncing: Promise<void> | null = null;
  function resync(): Promise<void> {
    if (resyncing) return resyncing;
    const run = doResync().finally(() => {
      // 成功した doResync は自分で外す。その後に始まった取り直しを消さない
      if (resyncing === run) resyncing = null;
    });
    resyncing = run;
    return run;
  }

  async function doResync() {
    if (stopped()) return;
    const result = await fetchCollab();
    if (stopped()) return;
    if (!result) {
      offline(resync);
      return;
    }
    if (!result.data) {
      fail(result.response.status);
      return;
    }
    let collab = result.data.collab ?? null;
    if (collab && collab.schema > options.schemaVersion) {
      closeSource();
      set({ status: 'outdated' });
      return;
    }
    // 状態が無い・作り直された: 手元を捨てる（送信待ちは古い epoch のもの）
    if (epoch !== null && (!collab || collab.epoch !== epoch)) {
      newDoc();
      snapshot.reset = true;
    }
    if (!collab) {
      collab = await initialize(result.data.file.etag);
      if (!collab || stopped()) return;
    }
    if (epoch !== null && collab.epoch !== epoch) {
      newDoc();
      snapshot.reset = true;
    }
    epoch = collab.epoch;
    applyState(collab);
    retryDelay = 1000;
    // ここから先は同期で進む。取り直しは済んだので、編集の再開と flush の予約を止めない
    resyncing = null;
    recovered(resync);
    refreshParticipants();
    // 自分の awareness を出し直す（つなぎ直した相手に見えるように）
    awarenessDirty.add(snapshot.doc.clientID);
    scheduleAwareness();
    void pump();
    // 前の人が flush せずに閉じた分を書く
    settle(0);
  }

  // ---- 送信 ----

  async function pump() {
    if (sending || !epoch || stopped() || pending.length === 0) return;
    sending = true;
    const generation = snapshot.generation;
    const count = pending.length;
    const update = count === 1 ? pending[0]! : Y.mergeUpdates(pending.slice(0, count));
    let result;
    try {
      result = await fetchClient
        .POST(DRIVE_FILE_COLLAB_UPDATES_PATH, {
          params: { path },
          body: { epoch, schema: options.schemaVersion, update: toBase64(update) },
        })
        .then(unavailable)
        .catch(() => null);
    } finally {
      if (snapshot.generation === generation) sending = false;
    }
    // 旧世代の応答は何も変えない
    if (disposed || snapshot.generation !== generation) return;
    if (!result) {
      offline(pump);
      return;
    }
    if (result.data) {
      pending.splice(0, count);
      lastOwnSeq = Math.max(lastOwnSeq, result.data.seq);
      markSeen(result.data.seq);
      retryDelay = 1000;
      recovered(pump);
      settle();
      void pump();
      return;
    }
    if (result.response.status === 409) {
      await resync();
      return;
    }
    fail(result.response.status);
  }

  async function flush() {
    if (flushing || !needsFlush() || !epoch || !codec) return;
    const seq = contiguous;
    flushing = true;
    const generation = snapshot.generation;
    const markdown = codec.toMarkdown(snapshot.doc);
    let result;
    try {
      result = await fetchClient
        .POST(DRIVE_FILE_COLLAB_FLUSH_PATH, {
          params: { path },
          body: {
            epoch,
            schema: options.schemaVersion,
            seq,
            markdown,
          },
        })
        .then(unavailable)
        .catch(() => null);
    } finally {
      if (snapshot.generation === generation) flushing = false;
    }
    if (disposed || snapshot.generation !== generation) return;
    if (!result) {
      // 待つ間に保存済みと分かっていれば再送が残らないので、offline にすると戻せない
      if (contiguous > flushedSeq) offline(retryFlush);
      return;
    }
    if (result.data) {
      flushedSeq = Math.max(flushedSeq, result.data.flushed_seq);
      options.onFlushed?.(result.data.file, result.data.flushed_seq > seq ? null : markdown);
      recovered(retryFlush);
      unflushedSince = performance.now();
      settle();
      return;
    }
    const status = result.response.status;
    if (status === 409 || status === 400) {
      await resync();
      return;
    }
    if (status === 413) {
      const message = (result.error as { message?: unknown } | undefined)?.message;
      rejected = { seq, state: message === 'document-too-large' ? 'body-too-large' : 'quota' };
      recovered(retryFlush);
      unflushedSince = performance.now();
      settle();
      return;
    }
    fail(status);
  }

  // ---- SSE ----

  function closeSource() {
    source?.close();
    source = null;
    clearTimeout(timers.reconnect);
  }

  function connect() {
    closeSource();
    if (stopped()) return;
    const url = `${apiBase}${DRIVE_FILE_COLLAB_EVENTS_PATH.replace('{tenant_id}', options.tenantId).replace('{id}', options.fileId)}`;
    const create =
      options.createEventSource ?? ((u: string) => new EventSource(u, { withCredentials: true }));
    const events = create(url);
    source = events;
    // 購読が成立する前の更新は届かないので、つなぐたびに状態を取り直す
    events.addEventListener('open', () => void resync());
    events.addEventListener('update', (event) => {
      const {
        epoch: eventEpoch,
        seq,
        data,
      } = JSON.parse((event as MessageEvent<string>).data) as {
        epoch: string;
        seq: number;
        data: string;
      };
      // 別の世代の更新は当てない（reset の後に古い世代の発行が届き得る）。手元が古ければ取り直す
      if (eventEpoch !== epoch) {
        if (epoch !== null) void resync();
        return;
      }
      if (seq > contiguous && !ahead.has(seq)) {
        Y.applyUpdate(snapshot.doc, fromBase64(data), REMOTE);
      }
      markSeen(seq);
      settle();
    });
    events.addEventListener('awareness', (event) => {
      const { data } = JSON.parse((event as MessageEvent<string>).data) as { data: string };
      try {
        applyAwarenessUpdate(snapshot.awareness, fromBase64(data), REMOTE);
      } catch {
        // 壊れた awareness は表示にしか使わないので捨てる
      }
    });
    events.addEventListener('reset', () => void resync());
    events.addEventListener('error', () => {
      if (source !== events) return;
      if (snapshot.status === 'synced') set({ status: 'offline' });
      // ブラウザが再接続を諦めたら開き直す
      if (events.readyState === 2) {
        timers.reconnect = setTimeout(connect, retryDelay);
        retryDelay = Math.min(retryDelay * 2, timing.retryMax);
      }
    });
  }

  // ---- タブの可視 ----

  /** 自分の入力が本文に書かれていない（他の人の更新は、その人が送り終えているので数えない） */
  const hasUnsaved = () => pending.length > 0 || sending || lastOwnSeq > flushedSeq;

  function pause() {
    if (hasUnsaved()) {
      timers.hidden = setTimeout(pause, timing.hiddenClose);
      return;
    }
    paused = true;
    closeSource();
    removeAwarenessStates(snapshot.awareness, [snapshot.doc.clientID], 'local');
  }

  function onVisibilityChange() {
    if (!visibility) return;
    clearTimeout(timers.hidden);
    timers.hidden = undefined;
    if (visibility.visibilityState === 'hidden') {
      timers.hidden = setTimeout(pause, timing.hiddenClose);
      return;
    }
    if (paused && !stopped()) {
      paused = false;
      snapshot.awareness.setLocalStateField('user', user);
      connect();
    }
  }

  // ---- 入口 ----

  async function start() {
    newDoc();
    const result = await fetchCollab();
    if (disposed) return;
    if (!result) {
      offline(start);
      return;
    }
    // 読むだけの人（403）・編集できないファイル（400）は、保存済みの本文の描画に留まる
    if (!result.data) {
      if (result.response.status === 403 || result.response.status === 400) {
        set({ status: 'readonly' });
      } else {
        fail(result.response.status);
      }
      return;
    }
    if (result.data.collab && result.data.collab.schema > options.schemaVersion) {
      set({ status: 'outdated' });
      return;
    }
    codec = await options.loadCodec();
    if (disposed) return;
    visibility?.addEventListener('visibilitychange', onVisibilityChange);
    connect();
  }

  /**
   * 画面を離れる。送信待ちの写しを送り、無くて未 flush なら flush する。
   * 状態を読むだけで書かず、応答も見ない（送信待ちを消すのは受理の応答を見た pump だけ）
   */
  function leave() {
    if (!epoch || !codec || stopped()) return;
    if (pending.length > 0) {
      // flush は送った更新の seq が要るので、ここでは送るだけ（次に開いた人が flush する）。
      // ページが残れば pump が同じ更新をもう一度送り、重複は収束する
      const body = {
        epoch,
        schema: options.schemaVersion,
        update: toBase64(Y.mergeUpdates(pending)),
      };
      void fetchClient
        .POST(DRIVE_FILE_COLLAB_UPDATES_PATH, {
          params: { path },
          body,
          keepalive: fitsKeepalive(body),
        })
        .catch(() => undefined);
    } else if (!sending && ahead.size === 0 && contiguous > flushedSeq) {
      const body = {
        epoch,
        schema: options.schemaVersion,
        seq: contiguous,
        markdown: codec.toMarkdown(snapshot.doc),
      };
      void fetchClient
        .POST(DRIVE_FILE_COLLAB_FLUSH_PATH, {
          params: { path },
          body,
          keepalive: fitsKeepalive(body),
        })
        .catch(() => undefined);
    }
  }

  function dispose() {
    if (disposed) return;
    leave();
    if (epoch && snapshot.awareness) {
      removeAwarenessStates(snapshot.awareness, [snapshot.doc.clientID], 'local');
      void sendAwareness(true);
    }
    disposed = true;
    closeSource();
    for (const timer of Object.values(timers)) clearTimeout(timer);
    retries.clear();
    visibility?.removeEventListener('visibilitychange', onVisibilityChange);
    snapshot.awareness?.destroy();
    snapshot.doc.destroy();
  }

  return {
    snapshot,
    start,
    dispose,
    leave,
    /** bfcache から戻った。閉じられたまま error の出ない SSE を開き直す（open → resync → pump） */
    reconnect: () => {
      if (!paused) connect();
    },
    hasUnsaved,
    /** ⌘S。413 で断られた本文も送り直す。送信待ちがあれば、受理されてから flush する */
    flushNow: () => {
      // 止まった後は結果が出ないので、表示を変えない
      if (stopped()) return;
      rejected = null;
      settle(0);
    },
    dismissReset: () => set({ reset: false }),
  };
}

export type CollabSession = ReturnType<typeof createCollabSession>;

/**
 * セッションの寿命をコンポーネントに結ぶ。`enabled` が真になったら（クライアントでだけ）始める。
 */
export function useDocumentCollab(options: {
  tenantId: MaybeRefOrGetter<string>;
  fileId: MaybeRefOrGetter<string>;
  enabled: MaybeRefOrGetter<boolean>;
  user: MaybeRefOrGetter<{ id: string; name: string } | null>;
  schemaVersion: number;
  loadCodec: () => Promise<CollabCodec>;
  onFlushed?: (file: DriveFile, markdown: string | null) => void;
}) {
  const state = shallowRef<CollabSnapshot | null>(null);
  let session: CollabSession | null = null;
  let mounted = false;

  function begin() {
    const user = toValue(options.user);
    if (session || !mounted || !toValue(options.enabled) || !user) return;
    const current = createCollabSession({
      tenantId: toValue(options.tenantId),
      fileId: toValue(options.fileId),
      user,
      schemaVersion: options.schemaVersion,
      loadCodec: options.loadCodec,
      onFlushed: options.onFlushed,
      onChange: () => {
        state.value = { ...current.snapshot };
      },
    });
    session = current;
    state.value = { ...current.snapshot };
    void current.start();
  }

  function onPageHide() {
    session?.leave();
  }

  function onPageShow(event: PageTransitionEvent) {
    if (event.persisted) session?.reconnect();
  }

  onMounted(() => {
    mounted = true;
    window.addEventListener('pagehide', onPageHide);
    window.addEventListener('pageshow', onPageShow);
    begin();
  });
  watch([() => toValue(options.enabled), () => toValue(options.user)], begin);
  onBeforeUnmount(() => {
    window.removeEventListener('pagehide', onPageHide);
    window.removeEventListener('pageshow', onPageShow);
    session?.dispose();
    session = null;
  });

  return {
    state,
    hasUnsaved: () => session?.hasUnsaved() ?? false,
    flushNow: () => session?.flushNow(),
    dismissReset: () => session?.dismissReset(),
  };
}
