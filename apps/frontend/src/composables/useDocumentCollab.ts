/**
 * ドキュメントの共同編集のセッション（docs/dev/design/document-collab.md）。
 *
 * 持ち主は画面を開いてから離れるまでの 1 つのセッション。Y の文書・送信待ち・SSE の接続・
 * awareness（カーソル・名前）を持ち、サーバーとの間で次を行う。
 * - 受信は SSE（`update` / `awareness` / `reset`）、送信は POST
 * - 入力は即時に手元の文書へ入り、送信待ちに貯めて 1 本ずつ送る。送れたら seq を受け取る
 * - 送信待ちが空で seq に欠番が無いときだけ、その瞬間の文書を Markdown にして flush する
 * - epoch が変わった（外部の本文更新）ら、文書を捨てて作り直す
 * - 401（セッション切れ）では止まらない。送信待ちを残して送り直し、サインインし直した後に送り切る
 * - 別の利用者でサインインし直したかは、サーバーが `X-Collab-User` で見て 403 で断る。ここでは比べない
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
  sessionRestored,
} from '@/lib/api-vue-query';

type CollabState = components['schemas']['CollabStateResponse'];

type CollabStatus =
  | 'connecting'
  | 'readonly'
  | 'synced'
  | 'offline'
  | 'signed-out'
  | 'other-account'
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
  /** 状態の取り直し・更新・flush の通信を打ち切るまで。応答が来ないと、編集が止まったままになる */
  requestTimeout: 30_000,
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
export function fitsKeepalive(body: unknown, budget = KEEPALIVE_BUDGET): boolean {
  return bodyBytes(body) <= budget;
}

const KEEPALIVE_BUDGET = 60 * 1024;
const bodyBytes = (body: unknown) => new TextEncoder().encode(JSON.stringify(body)).length;

/**
 * 応答を待つ要求（要求 ID を付けた範囲）の上限。サーバーはクライアントごとに新しい 16 個の記録
 * （`MAX_CLIENT_REQUESTS`、この値の 2 倍）を残すので、待っている要求の記録は消えない
 */
const MAX_OUTBOX = 8;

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
  /**
   * 開いた後に本文が書かれたと分かったときに呼ぶ（自分の flush の応答か、状態の取り直しで知る）。
   * markdown は自分の flush が書いた本文。他の人の本文かもしれなければ null。
   * 応答のファイル情報は、番号より先に読んだ古い値のことがあるので渡さない（受け手が取り直す）
   */
  onFlushed?: (markdown: string | null) => void;
  timing?: Partial<typeof COLLAB_TIMING>;
  visibility?: Pick<Document, 'visibilityState' | 'addEventListener' | 'removeEventListener'>;
};

/** セッションを作り直しても同じ値に戻らないよう、全部のセッションで通して数える */
let generations = 0;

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
  // セッションを作った利用者を全部の要求に付ける。認証した利用者と違えば、サーバーが受けない
  const params = {
    path: { tenant_id: options.tenantId, id: options.fileId },
    header: { 'X-Collab-User': options.user.id },
  };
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
  /** まだ要求 ID を付けていない更新 */
  let pending: Uint8Array[] = [];
  /** サーバーが要求の記録を残す単位（セッションごとに 1 つ） */
  const clientId = crypto.randomUUID();
  /**
   * 要求 ID を付けた範囲で、受理の応答を見ていないもの。先頭が送信中か再送待ち。
   * ID を付けた後は更新を足さず、結合もし直さない（同じ ID には同じバイト列だけを結ぶ）
   */
  let outbox: { id: string; update: Uint8Array }[] = [];
  let sending = false;
  /** 応答を待っている flush の seq（1 以上）。無ければ 0 */
  let flushing = 0;
  /** 本文に書かれていない分を受け取った時刻。flush の応答が来たら数え直す */
  let unflushedSince: number | null = null;
  /** 最後に 413 で断られた flush。seq 以上が本文に書かれるか、文書を作り直すまで残る */
  let rejected: { seq: number; state: 'quota' | 'body-too-large' } | null = null;
  /** flush のタイマーを張ったときの contiguous（進んだら張り直す） */
  let scheduledSeq = 0;
  // 更新のたびに引き直すと、他の人の入力が続く間の flush の間隔が定まらないので、開いたときに決める
  const followWait = timing.followDelay + Math.random() * timing.followSpread;
  let retryDelay = 1000;

  /** 状態の取り直しの要求の番号。要求のたびに増える */
  let wanted = 0;
  /** 最後に当てた GET を始めたときの wanted */
  let applied = 0;
  /** 編集を止めている要求の番号。applied がここに届くまで、編集も通常の flush も再開しない */
  let hold = 0;
  let resyncing = false;
  /** SSE が error を出し、まだ open していない */
  let lost = false;
  /** 通信が失敗し、再送がまだ済んでいない */
  let recovering = false;
  /** 一度でも synced になった */
  let everSynced = false;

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
  const inFlight = () => pending.length > 0 || outbox.length > 0 || sending || ahead.size > 0;

  /** 編集を止めた要求より後に始めた GET の応答を当てた */
  const verified = () => applied >= hold;

  const needsFlush = () =>
    !inFlight() &&
    // 取り直しの前の文書を書かない。取り直しの最後に settle が予約し直す。
    // SSE が切れているだけなら書く。見落とした更新は大きい seq で後から書かれ、本文は戻らない。
    // 書かずに待つと ETag が変わらず、古い本文に基づく外部の PUT が受理済みの入力を消す
    verified() &&
    contiguous > flushedSeq &&
    !(rejected && rejected.seq >= contiguous) &&
    !!epoch &&
    !!codec &&
    !stopped();

  /** 実行中の flush の結果を待たないと、保存できたか分からない（別の経路で書かれていれば待たない） */
  const awaitingFlush = () => flushing > flushedSeq;

  /** 編集できるか（connecting・synced・offline）を今の事実から決める。止まった状態は変えない */
  function settleStatus() {
    if (stopped()) return;
    // 待つ相手（再送のタイマーか実行中の通信）が無いのに、止め続けない
    if (timers.retry === undefined && !sending && !awaitingFlush() && !resyncing)
      recovering = false;
    let status: CollabStatus = 'connecting';
    if (source?.readyState === 1 && verified() && !recovering) status = 'synced';
    // 別のアカウントは、最初の GET で断られても知らせる（画面が /me を取り直して開き直す）
    else if (blocked === 'other-account') status = 'other-account';
    else if (everSynced && (lost || recovering)) status = blocked ?? 'offline';
    if (status === 'synced') everSynced = true;
    if (snapshot.status !== status) set({ status });
  }

  /**
   * 今の事実から、編集できるか・保存の状態・flush の予約を決め直す。connecting・synced・offline・signed-out と
   * saveState と flush のタイマーを書くのはここだけで、出来事の届く順序に依らない。
   * 事実（送信待ち・seq・413・再送待ち・取り直しの番号・SSE の接続）を変えた所は必ず呼ぶ:
   * 手元の入力、pump と flush の応答、SSE の更新・切断・開閉、取り直しの要求と終わり、
   * offline と再送の発火、newDoc、flushNow
   */
  function settle(delay?: number) {
    if (rejected && flushedSeq >= rejected.seq) rejected = null;
    // 書くものが無いなら、flush の再送は待たない
    if (contiguous <= flushedSeq) forgetRetry(retryFlush);
    settleStatus();

    let saveState: SaveState = 'saving';
    if (!inFlight() && contiguous <= flushedSeq) saveState = 'saved';
    // 止まった後は送らないので「保存中…」を出さない。401 の送り直しを待つ間も再送待ちで unsaved
    else if (timers.retry !== undefined || stopped()) saveState = 'unsaved';
    else if (rejected) saveState = rejected.state;
    if (snapshot.saveState !== saveState) set({ saveState });

    // 断られた seq のままの間も送るものが無い。数え続けると、次の更新で全員が待たずに送る
    if (contiguous <= flushedSeq || (rejected && rejected.seq >= contiguous)) unflushedSince = null;
    else unflushedSince ??= performance.now();

    // flush か取り直しの再送を待つ間に予約すると、再送の間隔を空けずに送り続ける
    const retrying = delay === undefined && (retries.has(retryFlush) || retries.has(runResync));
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

  const retryFlush = () => {
    // 今は送れない（欠番・送信待ち・取り直し待ち）なら再送を残す。外すと、保存できないまま編集を再開する
    if (!flushing && !needsFlush()) offline(retryFlush);
    // 同期で flushing を立てる。タイマーを挟むと、結果を待つ間に編集を再開する
    else void flush();
  };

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
    outbox = [];
    // 旧世代の応答は待たない（応答は世代の番号で見分けて捨てる）
    sending = false;
    flushing = 0;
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
      generation: ++generations,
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
        params,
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
        if (ahead.size > 0) resync(false);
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
    settle();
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

  function offline(retry: () => unknown) {
    // 止まった後に届いた失敗で、エディタを出し直さない
    if (stopped()) return;
    recovering = true;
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

  /**
   * サーバーが受けない理由。401 か別の利用者の 403 を受けてから、受理される応答を見るまで残る。
   * セッションの事実なので newDoc では戻さない
   */
  let blocked: 'signed-out' | 'other-account' | null = null;

  /**
   * サーバーの一時的な失敗（5xx・429）と 401（セッション切れ）は、通信の失敗と同じく null にして
   * 送り直させる。それ以外の応答は認証が通った証拠なので、共通の「セッションが切れました」も戻す
   * （他の API が先に 401 を受けていても、ここで /signin への移動の予約を取り消す）。
   * 別の利用者でサインインし直したかはサーバーが比べる（`collab-user-mismatch`）。送信待ちを残して
   * 送り直し、元の利用者に戻れば送り切る
   */
  function unavailable<T extends { response: Response }>(result: T): T | null {
    const status = result.response.status;
    if (status === 401) {
      blocked = 'signed-out';
      return null;
    }
    if (status >= 500 || status === 429) return null;
    const message = (result as { error?: { message?: unknown } }).error?.message;
    if (status === 403 && message === 'collab-user-mismatch') {
      // 認証は通っているので、共通のセッション切れの帯と /signin への移動の予約は取り消す
      blocked = 'other-account';
      sessionRestored();
      return null;
    }
    return authenticated(result);
  }

  /**
   * 共同編集の要求を送る。時間切れ・通信の失敗と、送り直す応答（unavailable）は null。
   * 2FA の途中（半認証）のセッションも 403 を返すので、403（mismatch 以外）の後は /me を引く。
   * /me も拒否なら 401 と同じく送り直しを続け、2FA が済んだ後に送り切る。/me が通っても、
   * その 403 は /me より前の半認証のものかもしれない（別のタブで間に 2FA が済む）ので、すぐ 1 回
   * 送り直し、/me が通った後に送った要求の 403 だけを権限の喪失とする
   */
  async function request<T extends { response: Response; error?: unknown }>(
    run: (signal: AbortSignal) => Promise<T>,
    verified = false,
  ): Promise<T | null> {
    const generation = snapshot.generation;
    const result = await withTimeout(run).catch(() => null);
    if (!result) return null;
    const message = (result.error as { message?: unknown } | undefined)?.message;
    if (result.response.status !== 403 || message === 'collab-user-mismatch') {
      return unavailable(result);
    }
    // /me も打ち切る。応答しないと、flush や取り直しの待ちが解けない
    const me = await withTimeout((signal) => fetchClient.GET('/v1/auth/me', { signal })).catch(
      () => null,
    );
    if (!me) return null;
    // 待つ間に破棄された・世代が替わったなら、古い本文を送り直さない（呼び出し側は旧世代の結果を捨てる）
    if (disposed || snapshot.generation !== generation) return null;
    if (me.response.ok) return verified ? authenticated(result) : request(run, true);
    if (me.response.status === 401 || me.response.status === 403) blocked = 'signed-out';
    return null;
  }

  function authenticated<T>(result: T): T {
    blocked = null;
    sessionRestored();
    return result;
  }

  // ---- 状態の取得・作成 ----

  /** 時間切れなら通信を打ち切る（呼び出し側では通信の失敗になり、遅れて来た応答は捨てられる） */
  function withTimeout<T>(run: (signal: AbortSignal) => Promise<T>): Promise<T> {
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), timing.requestTimeout);
    return run(abort.signal).finally(() => clearTimeout(timer));
  }

  async function fetchCollab() {
    return request((signal) => fetchClient.GET(DRIVE_FILE_COLLAB_PATH, { params, signal }));
  }

  /**
   * 状態が無いので、本文から作って出す。作れなければ null。
   * etag は本文より先に取った GET の JSON のもの。中継（Cloudflare）が ETag ヘッダーを
   * 弱めたり消したりしても変わらず、本文がその後に変わればサーバーが 409 にする
   */
  async function initialize(etag: string): Promise<CollabState | null> {
    const content = await withTimeout((signal) =>
      driveFileContentQueryOptions(options.fileId).queryFn({ signal }),
    ).catch(() => null);
    if (!content || !codec) {
      offline(runResync);
      return null;
    }
    const state = codec.toInitialState(content.body);
    const result = await request((signal) =>
      fetchClient.POST(DRIVE_FILE_COLLAB_PATH, {
        params,
        body: {
          state: toBase64(state),
          schema: options.schemaVersion,
          etag,
        },
        signal,
      }),
    );
    if (!result) {
      offline(runResync);
      return null;
    }
    if (result.data) return result.data;
    // 409: 本文が変わった・版が古い。取り直して見分ける
    if (result.response.status === 409) {
      offline(runResync);
      return null;
    }
    fail(result.response.status);
    return null;
  }

  /**
   * 手元が古いかもしれないので、この後に始める GET で状態を取り直す。実行中の GET は要求より前の
   * 状態を返し得るので、終わった後にもう 1 回取る。suspend が偽なのは欠番だけ
   * （同じ epoch の中の出来事で、入力は失われない）
   */
  function resync(suspend = true) {
    wanted += 1;
    if (suspend) hold = wanted;
    settle();
    void runResync();
  }

  async function runResync() {
    if (resyncing) return;
    resyncing = true;
    try {
      while (applied < wanted && !stopped()) {
        const target = wanted;
        if (!(await doResync())) break;
        applied = target;
        forgetRetry(runResync);
        // 欠番の要求が残っていてもう 1 回取る間も、編集は再開する
        settleStatus();
        retryDelay = 1000;
        refreshParticipants();
        // 自分の awareness を出し直す（つなぎ直した相手に見えるように）
        awarenessDirty.add(snapshot.doc.clientID);
        scheduleAwareness();
        void pump();
      }
    } finally {
      resyncing = false;
      // 前の人が flush せずに閉じた分は、取り直せたらすぐ書く
      settle(applied === wanted ? 0 : undefined);
    }
  }

  /** 状態を 1 回取り直して当てる。当てずに終わったら偽（送り直しの予約か、止まる理由は中で決める） */
  async function doResync(): Promise<boolean> {
    const result = await fetchCollab();
    if (stopped()) return false;
    if (!result) {
      offline(runResync);
      return false;
    }
    if (!result.data) {
      fail(result.response.status);
      return false;
    }
    let collab = result.data.collab ?? null;
    if (collab && collab.schema > options.schemaVersion) {
      closeSource();
      set({ status: 'outdated' });
      return false;
    }
    // 状態が無い・作り直された: 手元を捨てる（送信待ちは古い epoch のもの）
    if (epoch !== null && (!collab || collab.epoch !== epoch)) {
      newDoc();
      snapshot.reset = true;
    }
    if (!collab) {
      collab = await initialize(result.data.file.etag);
      if (!collab || stopped()) return false;
    }
    if (epoch !== null && collab.epoch !== epoch) {
      newDoc();
      snapshot.reset = true;
    }
    const renewed = collab.epoch !== epoch;
    epoch = collab.epoch;
    const before = flushedSeq;
    applyState(collab);
    // 開いた後に、本文が書かれていた（自分の flush の応答が来ない、切れている間に他の人が書いた）か、
    // 外部の更新で替わっていた。書いたのが他の人のこともあるので、本文は渡さない
    if (applied > 0 && (renewed || flushedSeq > before)) options.onFlushed?.(null);
    return true;
  }

  // ---- 送信 ----

  /** 送信待ちを 1 つの範囲にまとめ、要求 ID を付ける */
  function seal() {
    if (pending.length === 0 || outbox.length >= MAX_OUTBOX) return;
    const update = pending.length === 1 ? pending[0]! : Y.mergeUpdates(pending);
    outbox.push({ id: crypto.randomUUID(), update });
    pending = [];
  }

  const updateBody = (batch: { id: string; update: Uint8Array }) => ({
    epoch: epoch!,
    schema: options.schemaVersion,
    update: toBase64(batch.update),
    request_id: batch.id,
    client_id: clientId,
  });

  async function pump() {
    if (sending || !epoch || stopped()) return;
    // 応答待ちが無いときだけ封をするので、通常は応答待ちが 1 つ
    if (outbox.length === 0) seal();
    const batch = outbox[0];
    if (!batch) return;
    sending = true;
    const generation = snapshot.generation;
    const body = updateBody(batch);
    let result;
    try {
      // 失敗と時間切れの後は、同じ範囲を同じ要求 ID で送り直す。サーバーは 1 回だけ預かる
      result = await request((signal) =>
        fetchClient.POST(DRIVE_FILE_COLLAB_UPDATES_PATH, { params, body, signal }),
      );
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
      if (outbox[0] === batch) outbox.shift();
      lastOwnSeq = Math.max(lastOwnSeq, result.data.seq);
      markSeen(result.data.seq);
      retryDelay = 1000;
      forgetRetry(pump);
      // 送信待ちが残っていれば、先に送り始める。settle が先だと、受理される前に編集を再開する
      void pump();
      // この更新を待って見送った flush の再送は、つながったのですぐ送る
      settle(retries.has(retryFlush) ? 0 : undefined);
      return;
    }
    if (result.response.status === 409) {
      resync();
      return;
    }
    fail(result.response.status);
  }

  async function flush() {
    if (flushing || !needsFlush() || !epoch || !codec) return;
    const seq = contiguous;
    flushing = seq;
    const generation = snapshot.generation;
    const markdown = codec.toMarkdown(snapshot.doc);
    const body = { epoch, schema: options.schemaVersion, seq, markdown };
    let result;
    try {
      result = await request((signal) =>
        fetchClient.POST(DRIVE_FILE_COLLAB_FLUSH_PATH, {
          params,
          body,
          signal,
        }),
      );
    } finally {
      if (snapshot.generation === generation) flushing = 0;
    }
    if (disposed || snapshot.generation !== generation) return;
    if (!result) {
      // 待つ間に別の経路で書かれていたら、失敗で編集を止めない。残りがあれば settle が予約する
      if (seq <= flushedSeq) settle();
      else offline(retryFlush);
      return;
    }
    if (result.data) {
      // 取り直しで先に分かっていた保存は、知らせてある
      if (result.data.flushed_seq > flushedSeq) {
        flushedSeq = result.data.flushed_seq;
        options.onFlushed?.(flushedSeq > seq ? null : markdown);
      }
      forgetRetry(retryFlush);
      unflushedSince = performance.now();
      settle();
      return;
    }
    const status = result.response.status;
    if (status === 409 || status === 400) {
      resync();
      return;
    }
    if (status === 413) {
      const message = (result.error as { message?: unknown } | undefined)?.message;
      rejected = { seq, state: message === 'document-too-large' ? 'body-too-large' : 'quota' };
      forgetRetry(retryFlush);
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
    events.addEventListener('open', () => {
      lost = false;
      // 前の取り直しの失敗は、この後の GET が引き受ける。他に再送が無ければ、切れているとは出さない
      forgetRetry(runResync);
      if (retries.size === 0 && !sending && !awaitingFlush()) recovering = false;
      resync();
    });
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
      // 別の世代の更新は当てない（reset の後に古い世代の発行が届き得る）。手元が古ければ取り直す。
      // 世代がまだ無いときは、実行中の取得・作成の応答に入っていないかもしれない
      if (eventEpoch !== epoch) {
        if (epoch !== null || resyncing) resync();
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
    events.addEventListener('reset', () => resync());
    events.addEventListener('error', () => {
      if (source !== events) return;
      lost = true;
      settle();
      // ブラウザが再接続を諦めたら開き直す
      if (events.readyState === 2) {
        timers.reconnect = setTimeout(connect, retryDelay);
        retryDelay = Math.min(retryDelay * 2, timing.retryMax);
      }
    });
    settle();
  }

  // ---- タブの可視 ----

  /** 自分の入力が本文に書かれていない（他の人の更新は、その人が送り終えているので数えない） */
  const hasUnsaved = () =>
    pending.length > 0 || outbox.length > 0 || sending || lastOwnSeq > flushedSeq;

  function pause() {
    if (hasUnsaved()) {
      timers.hidden = setTimeout(pause, timing.hiddenClose);
      return;
    }
    paused = true;
    closeSource();
    settle();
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
   * 画面を離れる。送信待ちに要求 ID を付け、応答を見ていない範囲を全部送る。無くて未 flush なら flush する。
   * 応答は見ない（送信待ちを消すのは受理の応答を見た pump だけ）
   */
  function leave() {
    if (!epoch || !codec || stopped()) return;
    seal();
    if (outbox.length > 0) {
      // flush は送った更新の seq が要るので、ここでは送るだけ（次に開いた人が flush する）。
      // ページが残れば pump が同じ要求 ID で送り、サーバーは 1 回だけ預かる
      let budget = KEEPALIVE_BUDGET;
      for (const batch of outbox) {
        const body = updateBody(batch);
        // keepalive の枠は同時に送る要求の全部で分け合う
        const keepalive = fitsKeepalive(body, budget);
        if (keepalive) budget -= bodyBytes(body);
        void fetchClient
          .POST(DRIVE_FILE_COLLAB_UPDATES_PATH, { params, body, keepalive })
          .catch(() => undefined);
      }
    } else if (pending.length === 0 && !sending && ahead.size === 0 && contiguous > flushedSeq) {
      const body = {
        epoch,
        schema: options.schemaVersion,
        seq: contiguous,
        markdown: codec.toMarkdown(snapshot.doc),
      };
      void fetchClient
        .POST(DRIVE_FILE_COLLAB_FLUSH_PATH, {
          params,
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
    /** 未保存があり、まだ保存できる見込みがある（止まった後は偽）。/signin への自動の移動を止める条件 */
    awaitingSave: () => !stopped() && hasUnsaved(),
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
  onFlushed?: (markdown: string | null) => void;
}) {
  const state = shallowRef<CollabSnapshot | null>(null);
  let session: CollabSession | null = null;
  let sessionUser: string | null = null;
  let mounted = false;

  function begin() {
    const user = toValue(options.user);
    // 利用者が替わった。失うものが無ければ新しい利用者で開き直す。未保存があれば、
    // セッションは元の利用者のまま待つ（サーバーが別の利用者の送信を断る）
    if (session && user && user.id !== sessionUser && !session.hasUnsaved()) {
      session.dispose();
      session = null;
    }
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
    sessionUser = user.id;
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
    awaitingSave: () => {
      // state を読み、状態が替わるたびに computed（レイアウトの差し替えの抑止）が見直すようにする
      void state.value;
      return session?.awaitingSave() ?? false;
    },
    flushNow: () => session?.flushNow(),
    dismissReset: () => session?.dismissReset(),
  };
}
