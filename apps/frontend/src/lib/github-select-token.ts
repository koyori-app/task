/**
 * GitHub App インストール callback が渡すリポジトリ選択トークンの受け取り。
 *
 * backend はトークンを単独のフラグメント（`#github_select=...`）で返す。
 * クエリだと frontend / CDN のアクセスログと Referer に残るためで、その代わり
 * フラグメントはサーバーへ送られず Vike の pageContext にも現れない。
 * ハイドレーション時の history 書き換えで URL から落ちるため、読み取りが
 * 遅れると失われる。
 *
 * 設定ページはテナント / プロジェクトの ID を API で解決し終わるまで連携
 * セクションをマウントしないので、セクションの `onMounted` はハイドレーション
 * より数往復あとになる。そこで消える前に Vike の client entry
 * （`src/pages/+client.ts`）で退避し、セクションは退避先から引き取る。
 */

const STORAGE_KEY_PREFIX = 'github-select-token';

/** プロジェクト ID が判明する前の一時退避先（client entry が書き、セクションが引き取る） */
const PENDING_KEY = `${STORAGE_KEY_PREFIX}:pending`;

const FRAGMENT_PARAM = 'github_select';

/**
 * 認可トークン（GitHub のユーザー認可で確かめたインストールの候補を引くためのもの）。
 *
 * callback は選択トークンと同じくフラグメント（`#github_installations=...`）で返す。
 * 選択トークンとは別のキーに退避し、互いに上書きも破棄もしない。
 */
const AUTHORIZE_STORAGE_KEY_PREFIX = 'github-authorize-token';
const AUTHORIZE_PENDING_KEY = `${AUTHORIZE_STORAGE_KEY_PREFIX}:pending`;
const AUTHORIZE_FRAGMENT_PARAM = 'github_installations';

/**
 * Forgejo の選択トークン（Forgejo の OAuth2 の認可のあと、リポジトリを選ぶためのもの）。
 *
 * callback は `#forgejo_select=...` で返す。GitHub の選択トークンとは別のキーに退避する。
 */
const FORGEJO_STORAGE_KEY_PREFIX = 'forgejo-select-token';
const FORGEJO_PENDING_KEY = `${FORGEJO_STORAGE_KEY_PREFIX}:pending`;
const FORGEJO_FRAGMENT_PARAM = 'forgejo_select';

/**
 * GitLab の選択トークン（GitLab の OAuth2 の認可のあと、プロジェクトを選ぶためのもの）。
 *
 * callback は `#gitlab_select=...` で返す。GitHub・Forgejo の選択トークンとは別のキーに退避する。
 */
const GITLAB_STORAGE_KEY_PREFIX = 'gitlab-select-token';
const GITLAB_PENDING_KEY = `${GITLAB_STORAGE_KEY_PREFIX}:pending`;
const GITLAB_FRAGMENT_PARAM = 'gitlab_select';

/**
 * 退避したトークンと、それを受け取ったページのパス。
 *
 * パスを添えるのは、引き取り先を着地ページに限るため。プロジェクト ID は
 * client entry の時点では分からないので、パスで照合する。
 */
type PendingStash = { token: string; path: string };

function projectKey(projectId: string) {
  return `${STORAGE_KEY_PREFIX}:${projectId}`;
}

function authorizeProjectKey(projectId: string) {
  return `${AUTHORIZE_STORAGE_KEY_PREFIX}:${projectId}`;
}

function forgejoProjectKey(projectId: string) {
  return `${FORGEJO_STORAGE_KEY_PREFIX}:${projectId}`;
}

function gitlabProjectKey(projectId: string) {
  return `${GITLAB_STORAGE_KEY_PREFIX}:${projectId}`;
}

/**
 * sessionStorage を使えないときの退避先。
 *
 * プライベートモード・容量超過・埋め込みなどで sessionStorage は読み書きが
 * 例外になることがある。トークンは URL から落としてしまうので、書けなかった
 * ときに何も残らないと唯一の控えを失い、選択 UI が出ないまま連携できなくなる。
 *
 * client entry（`src/pages/+client.ts`）と連携セクションは同じモジュール
 * インスタンスを共有するので、ページの読み込みを跨がない範囲なら保てる。
 * ページ遷移やリロードでは失われるが、sessionStorage が使えない環境で
 * 保証できるのはそこまで。
 */
const memoryStash = new Map<string, string>();

/** sessionStorage はプライベートモードや権限設定で触れないことがある */
function readStorage(key: string): string | null {
  try {
    const stored = window.sessionStorage.getItem(key);
    if (stored !== null) return stored;
  } catch {
    // 触れないときはメモリの退避へ落ちる
  }
  return memoryStash.get(key) ?? null;
}

function writeStorage(key: string, value: string) {
  // sessionStorage へ書けたかどうかに関係なくメモリにも持つ。呼び出し側は
  // この直後に URL からトークンを落とすため、ここで取りこぼすと復旧できない。
  memoryStash.set(key, value);
  try {
    window.sessionStorage.setItem(key, value);
  } catch {
    // メモリ側だけで続ける
  }
}

function removeStorage(key: string) {
  memoryStash.delete(key);
  try {
    window.sessionStorage.removeItem(key);
  } catch {
    // メモリ側は消せているので続ける
  }
}

/**
 * フラグメントのトークンを退避し、URL から落とす。
 *
 * URL に残すと履歴とブラウザのアドレスバーにトークンが残り、リロードで
 * 期限切れのトークンが蘇る。ハイドレーションより前に呼ぶこと。
 */
export function stashSelectTokenFromUrl() {
  if (typeof window === 'undefined') return;

  const url = new URL(window.location.href);
  const hash = new URLSearchParams(url.hash.slice(1));
  // 選択トークンと認可トークンは別々の退避先へ入れる。backend はどちらかを単独の
  // フラグメントで返すが、他の断片と同居していてもそれだけを抜いて残りは保つ。
  let stashed = false;
  for (const [param, pendingKey] of [
    [FRAGMENT_PARAM, PENDING_KEY],
    [AUTHORIZE_FRAGMENT_PARAM, AUTHORIZE_PENDING_KEY],
    [FORGEJO_FRAGMENT_PARAM, FORGEJO_PENDING_KEY],
    [GITLAB_FRAGMENT_PARAM, GITLAB_PENDING_KEY],
  ] as const) {
    const token = hash.get(param);
    if (!token) continue;
    const stash: PendingStash = { token, path: url.pathname };
    writeStorage(pendingKey, JSON.stringify(stash));
    hash.delete(param);
    stashed = true;
  }
  if (!stashed) return;

  const rest = hash.toString();
  url.hash = rest ? `#${rest}` : '';
  window.history.replaceState(window.history.state, '', url);
}

/**
 * このプロジェクト向けのトークンを取り出す。
 *
 * 一時退避されたものは、着地ページと同じパスで開かれたときだけ引き取り、
 * 以降はプロジェクト単位の退避先へ移す（設定セクションを切り替えると
 * セクションは破棄されるため、タブ内で保持し続ける必要がある）。
 *
 * 一時退避は callback から戻った直後のものなので、プロジェクト単位に残っている
 * 以前の選択（再利用で受け取ったものや、選びかけのもの）より新しい。古い方を
 * 優先すると新しいアカウント・組織を選べず、古い方が期限切れなら新しい方まで
 * 一緒に捨ててしまうので、引き取れたら上書きする。
 */
export function takeSelectToken(projectId: string): string | null {
  if (typeof window === 'undefined') return null;

  const pending = takePendingToken(PENDING_KEY);
  if (pending) {
    writeStorage(projectKey(projectId), pending);
    return pending;
  }
  return readStorage(projectKey(projectId));
}

/** 着地ページで一時退避したトークンを 1 回だけ引き取る */
function takePendingToken(pendingKey: string): string | null {
  const raw = readStorage(pendingKey);
  if (!raw) return null;

  // 引き取りは 1 回だけ。パスが違って引き取らなかった分も、あとで別プロジェクトに
  // 紛れ込まないよう捨てる（トークンは backend 側も 10 分で切れる）。
  removeStorage(pendingKey);

  let stash: PendingStash;
  try {
    stash = JSON.parse(raw) as PendingStash;
  } catch {
    return null;
  }
  if (typeof stash?.token !== 'string' || stash.path !== window.location.pathname) return null;
  return stash.token;
}

/** 既存インストールの再利用で受け取ったトークンを、callback 経由のものと同じくタブ内に保持する */
export function keepSelectToken(projectId: string, token: string) {
  if (typeof window === 'undefined') return;
  writeStorage(projectKey(projectId), token);
}

/** 使い終わった（または無効になった）トークンを捨てる */
export function forgetSelectToken(projectId: string) {
  if (typeof window === 'undefined') return;
  removeStorage(projectKey(projectId));
  removeStorage(PENDING_KEY);
}

/**
 * このプロジェクト向けの認可トークンを取り出す。
 *
 * 規則は {@link takeSelectToken} と同じ（着地ページと同じパスで 1 回だけ引き取り、
 * 以降はプロジェクト単位の退避先から読む。引き取れたら以前のものを上書きする）。
 */
export function takeAuthorizeToken(projectId: string): string | null {
  if (typeof window === 'undefined') return null;

  const pending = takePendingToken(AUTHORIZE_PENDING_KEY);
  if (pending) {
    writeStorage(authorizeProjectKey(projectId), pending);
    return pending;
  }
  return readStorage(authorizeProjectKey(projectId));
}

/** 使い終わった（または無効になった）認可トークンを捨てる */
export function forgetAuthorizeToken(projectId: string) {
  if (typeof window === 'undefined') return;
  removeStorage(authorizeProjectKey(projectId));
  removeStorage(AUTHORIZE_PENDING_KEY);
}

/**
 * このプロジェクト向けの Forgejo の選択トークンを取り出す。
 *
 * 規則は {@link takeSelectToken} と同じ。
 */
export function takeForgejoSelectToken(projectId: string): string | null {
  if (typeof window === 'undefined') return null;

  const pending = takePendingToken(FORGEJO_PENDING_KEY);
  if (pending) {
    writeStorage(forgejoProjectKey(projectId), pending);
    return pending;
  }
  return readStorage(forgejoProjectKey(projectId));
}

/** 選び直しの間、Forgejo の選択トークンをタブ内に保持する */
export function keepForgejoSelectToken(projectId: string, token: string) {
  if (typeof window === 'undefined') return;
  writeStorage(forgejoProjectKey(projectId), token);
}

/** 使い終わった（または無効になった）Forgejo の選択トークンを捨てる */
export function forgetForgejoSelectToken(projectId: string) {
  if (typeof window === 'undefined') return;
  removeStorage(forgejoProjectKey(projectId));
  removeStorage(FORGEJO_PENDING_KEY);
}

/**
 * このプロジェクト向けの GitLab の選択トークンを取り出す。
 *
 * 規則は {@link takeSelectToken} と同じ。
 */
export function takeGitlabSelectToken(projectId: string): string | null {
  if (typeof window === 'undefined') return null;

  const pending = takePendingToken(GITLAB_PENDING_KEY);
  if (pending) {
    writeStorage(gitlabProjectKey(projectId), pending);
    return pending;
  }
  return readStorage(gitlabProjectKey(projectId));
}

/** 使い終わった（または無効になった）GitLab の選択トークンを捨てる */
export function forgetGitlabSelectToken(projectId: string) {
  if (typeof window === 'undefined') return;
  removeStorage(gitlabProjectKey(projectId));
  removeStorage(GITLAB_PENDING_KEY);
}
