/**
 * 自分のタブが送った変更要求の ID（`X-Task-Mutation-Id`）の短命な表。
 *
 * プロジェクトの SSE は、変更を起こした要求の ID を合図に載せて返す（TASK-651）。
 * 自分で取り直しを始めた変更の合図を、ここで見分けて二重の取り直しを避ける。
 * 表はタブの中だけに持ち、期限と件数で区切る（別のタブの ID は載らない）。
 */
const MUTATION_ID_HEADER = 'X-Task-Mutation-Id';
/** 合図が届くまで待つ上限。過ぎた ID は表から落とし、合図は通常どおり扱う */
const MUTATION_ID_TTL_MS = 30_000;
const MAX_ENTRIES = 200;

type Entry = {
  projectId: string;
  /** 応答の処理（自分の取り直しの開始）が済んだか。失敗した ID は表から落とす */
  done: boolean;
  /** 自分の取り直しが覆うキーか */
  covers: MutationCovers;
  expiresAt: number;
  /** 応答より先に届いた合図の保留。成功で true、失敗・期限切れで false を受ける */
  waiters: ((covered: boolean) => void)[];
};

const entries = new Map<string, Entry>();

function settle(id: string, covered: boolean) {
  const entry = entries.get(id);
  if (!entry) return;
  if (covered) entry.done = true;
  else entries.delete(id);
  for (const waiter of entry.waiters.splice(0)) waiter(covered);
}

function prune(now: number) {
  for (const [id, entry] of entries) {
    if (entry.expiresAt <= now) settle(id, false);
  }
  // 古いものから落とす（Map は入れた順）
  while (entries.size >= MAX_ENTRIES) settle(entries.keys().next().value as string, false);
}

/**
 * 1 回の操作で送る要求の ID をまとめて扱う。要求ごとに `next()` で ID を取り、
 * 自分の取り直しを始めたら `done()`、失敗したら `fail()` を呼ぶ。
 */
export function trackMutation(projectId: string, covers: MutationCovers) {
  const ids: string[] = [];
  return {
    /** 次の要求に付けるヘッダー */
    next(): Record<string, string> {
      const now = performance.now();
      prune(now);
      const id = crypto.randomUUID();
      entries.set(id, {
        projectId,
        done: false,
        covers,
        expiresAt: now + MUTATION_ID_TTL_MS,
        waiters: [],
      });
      ids.push(id);
      return { [MUTATION_ID_HEADER]: id };
    },
    done() {
      for (const id of ids) settle(id, true);
    },
    fail() {
      for (const id of ids) settle(id, false);
    },
  };
}

export type MutationCovers = (queryKey: readonly unknown[]) => boolean;

/**
 * 合図の ID が、このプロジェクトで自分の取り直しが覆う変更か。覆うなら覆うキーの判定を返す。
 * 応答の処理がまだなら、済むまで待つ Promise を返す。表に無い・別のプロジェクト・失敗・期限切れは
 * null（通常どおり扱う）。
 */
export function coveredBy(
  id: string | undefined,
  projectId: string,
): MutationCovers | null | Promise<MutationCovers | null> {
  if (!id) return null;
  prune(performance.now());
  const entry = entries.get(id);
  if (!entry || entry.projectId !== projectId) return null;
  if (entry.done) return entry.covers;
  return new Promise((resolve) => {
    const timer = setTimeout(
      () => settle(id, false),
      Math.max(0, entry.expiresAt - performance.now()),
    );
    entry.waiters.push((covered) => {
      clearTimeout(timer);
      resolve(covered ? entry.covers : null);
    });
  });
}

/** 試験用。表を空にする */
export function resetMutationIds() {
  entries.clear();
}
