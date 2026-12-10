/**
 * _parse.ts — GitHub・Forgejo・GitLab のパーマリンクの解釈と、抜粋をコードフェンスに包む処理。
 *
 * 依存は commit SHA の規則（`../commit-sha`、それ自体も依存を持たない）だけ。remark プラグイン (index.ts・SSR 側) と custom element (element.ts・
 * client 側) の両方が import し、「どの URL を抜粋にするか」の判定を 1 か所にする
 * (サーバが抜粋にすると決めた URL を、client が別の規則で読み直さない)。
 * backend の `service::{github,forgejo,gitlab}::snippets::parse_request` も同じ規則で検査する。
 */

import { COMMIT_SHA } from '../commit-sha';

/** commit SHA の形（40 桁か 64 桁）。パーマリンクは大文字も受けるので、小文字にそろえて見る */
const isCommitSha = (sha: string) => COMMIT_SHA.test(sha.toLowerCase());

/** パーマリンクが指すもの。`path` は復号済みで、区切りは `/`。 */
export type GithubPermalink = {
  readonly owner: string;
  readonly repo: string;
  /** 小文字の 40 桁（SHA-1）か 64 桁（SHA-256） */
  readonly sha: string;
  readonly path: string;
  /** 1 始まり。両端を含む */
  readonly start: number;
  readonly end: number;
};

const OWNER_RE = /^[A-Za-z0-9][A-Za-z0-9-]{0,38}$/;
const REPO_RE = /^[A-Za-z0-9._-]{1,100}$/;
/**
 * URL 全体の形。`URL` で解かずに文字列のまま読む: `URL` は `a/../b` や `%2e%2e`、`\` を
 * 先に畳んでしまい、畳む前の区分を検査できない。scheme と host は完全一致 (ポート・
 * 認証情報つきはここで外れる)。query は無しか `plain=1` だけ。列 (`C5`) は受けるが使わない。
 * 行は 7 桁まで。
 */
const PERMALINK_RE =
  /^https:\/\/github\.com\/([^?#\s\\]+)(?:\?plain=1)?#L(\d{1,7})(?:C\d+)?(?:-L(\d{1,7})(?:C\d+)?)?$/;
// eslint-disable-next-line no-control-regex -- 制御文字を含むパスを弾くための字種
const CONTROL_RE = /[\u0000-\u001f\u007f-\u009f]/;
/** path の長さの上限。backend (`MAX_PATH_BYTES`) と同じく UTF-8 のバイト数で数える */
const MAX_PATH_BYTES = 1024;

/**
 * `https://github.com/{owner}/{repo}/blob/{sha}/{path}[?plain=1]#L{start}[-L{end}]` だけを読む。
 * ブランチ名・短縮 SHA・行の指定が無い URL は null (GitHub もコミット SHA のリンクだけを展開する)。
 */
export function parseGithubPermalink(href: string): GithubPermalink | null {
  const match = PERMALINK_RE.exec(href);
  if (match === null) return null;
  const start = Number(match[2]);
  const end = match[3] === undefined ? start : Number(match[3]);
  if (start < 1 || end < start) return null;

  // 区分に割る: owner / repo / "blob" / sha / path...
  const [owner, repo, kind, sha, ...encodedPath] = (match[1] ?? '').split('/');
  if (owner === undefined || repo === undefined || sha === undefined) return null;
  if (kind !== 'blob' || encodedPath.length === 0) return null;
  if (!OWNER_RE.test(owner) || !validRepo(repo)) return null;
  if (!isCommitSha(sha)) return null;

  const path = decodePath(encodedPath);
  if (path === null) return null;
  return { owner, repo, sha: sha.toLowerCase(), path, start, end };
}

function validRepo(repo: string): boolean {
  return REPO_RE.test(repo) && repo !== '.' && repo !== '..';
}

/** path の区分を復号してつなぐ。区分か長さが規則に合わなければ null */
function decodePath(encodedPath: readonly string[]): string | null {
  const segments: string[] = [];
  for (const encoded of encodedPath) {
    let segment: string;
    try {
      segment = decodeURIComponent(encoded);
    } catch {
      return null;
    }
    // 復号した後に見る (`%2e%2e` や `%2F` で区分の検査をすり抜けさせない)
    if (segment === '' || segment === '.' || segment === '..') return null;
    if (segment.includes('/') || CONTROL_RE.test(segment)) return null;
    segments.push(segment);
  }
  const path = segments.join('/');
  if (new TextEncoder().encode(path).length > MAX_PATH_BYTES) return null;
  return path;
}

type OwnerRepoTarget = GithubPermalink & {
  readonly host: 'github' | 'forgejo';
  /** インスタンスの URL (サブパスを含む・末尾の `/` なし)。backend が許可の一覧と完全一致で照合する */
  readonly hostUrl: string;
};

type GitlabTarget = Omit<GithubPermalink, 'owner' | 'repo'> & {
  readonly host: 'gitlab';
  /**
   * `/-/blob/` の前の全体 (末尾の `/` なし)。インスタンスのサブパスと入れ子の名前空間の境は
   * 字だけでは決まらないので、ここでは割らない。backend が許可の一覧のインスタンスで割る
   */
  readonly projectUrl: string;
};

/** 抜粋を取るホストと、そこへ渡す値 */
export type PermalinkTarget = OwnerRepoTarget | GitlabTarget;

/** Forgejo の owner (ユーザー名・組織名)。GitHub と違い `.` と `_` を持てる。backend の `valid_owner` と同じ */
const FORGEJO_OWNER_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,39}$/;
/** サブパス (GitLab は名前空間も) の区分。復号しない (backend が許可の一覧と照合する) */
const HOST_PATH_SEGMENT_RE = /^[A-Za-z0-9._~-]+$/;

function validHostPathSegment(segment: string): boolean {
  return HOST_PATH_SEGMENT_RE.test(segment) && segment !== '.' && segment !== '..';
}

/**
 * Forgejo のパーマリンクの形。authority は host[:port] だけ (認証情報つきは外れる)。
 * query は無しか `display=source` だけ。
 */
const FORGEJO_PERMALINK_RE =
  /^https:\/\/([A-Za-z0-9.-]+(?::\d{1,5})?)\/([^?#\s\\]+)(?:\?display=source)?#L(\d{1,7})(?:-L(\d{1,7}))?$/;

/**
 * GitLab のパーマリンクの形。行の範囲は `#L3-5` で、後ろの行に `L` が付かない。
 * query の付いた URL (`?ref_type=heads` など) は読まない。
 */
const GITLAB_PERMALINK_RE =
  /^https:\/\/([A-Za-z0-9.-]+(?::\d{1,5})?)\/([^?#\s\\]+)#L(\d{1,7})(?:-(\d{1,7}))?$/;

/**
 * GitHub (`/blob/`)・Forgejo (`/src/commit/`)・GitLab (`/-/blob/`) のパーマリンクを読む。
 * ホストは問わない (許可の一覧に無いホストは backend が外へ通信せずに 404 にする)。
 */
export function parsePermalink(href: string): PermalinkTarget | null {
  const github = parseGithubPermalink(href);
  if (github !== null) return { ...github, host: 'github', hostUrl: 'https://github.com' };
  return parseForgejoPermalink(href) ?? parseGitlabPermalink(href);
}

/**
 * Forgejo は `https://{authority}{サブパス}/{owner}/{repo}/src/commit/{sha}/{path}#L{start}[-L{end}]`。
 * パスの先頭 2 区分を owner / repo と決め打ちせず、`/src/commit/{sha}/` の直前の 2 区分を owner / repo、
 * その前までを `hostUrl` にする (`https://example.org/git/o/n/...` は `https://example.org/git` の `o/n`)。
 */
function parseForgejoPermalink(href: string): OwnerRepoTarget | null {
  const match = FORGEJO_PERMALINK_RE.exec(href);
  if (match === null) return null;
  const start = Number(match[3]);
  const end = match[4] === undefined ? start : Number(match[4]);
  if (start < 1 || end < start) return null;

  const parts = (match[2] ?? '').split('/');
  // owner / repo の後ろに `src` `commit` {sha} が来る最初の位置
  const at = parts.findIndex(
    (part, i) =>
      i >= 2 && part === 'src' && parts[i + 1] === 'commit' && isCommitSha(parts[i + 2] ?? ''),
  );
  if (at === -1) return null;
  const prefix = parts.slice(0, at - 2);
  const owner = parts[at - 2]!;
  const repo = parts[at - 1]!;
  const sha = parts[at + 2]!;
  const encodedPath = parts.slice(at + 3);
  if (encodedPath.length === 0) return null;
  if (!prefix.every(validHostPathSegment)) return null;
  if (!FORGEJO_OWNER_RE.test(owner) || !validRepo(repo)) return null;

  const path = decodePath(encodedPath);
  if (path === null) return null;
  const hostUrl = ['https:/', match[1], ...prefix].join('/');
  return { host: 'forgejo', hostUrl, owner, repo, sha: sha.toLowerCase(), path, start, end };
}

/**
 * GitLab は `https://{authority}{サブパス}/{名前空間}/{プロジェクト}/-/blob/{sha}/{path}#L{start}[-{end}]`。
 * 名前空間は入れ子の group を持てる。`/-/blob/{sha}/` の前を全て `projectUrl` にする。
 */
function parseGitlabPermalink(href: string): GitlabTarget | null {
  const match = GITLAB_PERMALINK_RE.exec(href);
  if (match === null) return null;
  const start = Number(match[3]);
  const end = match[4] === undefined ? start : Number(match[4]);
  if (start < 1 || end < start) return null;

  const parts = (match[2] ?? '').split('/');
  // 名前空間とプロジェクト (2 区分以上) の後ろに `-` `blob` {sha} が来る最初の位置
  const at = parts.findIndex(
    (part, i) =>
      i >= 2 && part === '-' && parts[i + 1] === 'blob' && isCommitSha(parts[i + 2] ?? ''),
  );
  if (at === -1) return null;
  const project = parts.slice(0, at);
  if (!project.every(validHostPathSegment) || !validRepo(project.at(-1)!)) return null;
  const encodedPath = parts.slice(at + 3);
  if (encodedPath.length === 0) return null;

  const path = decodePath(encodedPath);
  if (path === null) return null;
  return {
    host: 'gitlab',
    projectUrl: ['https:/', match[1], ...project].join('/'),
    sha: parts[at + 2]!.toLowerCase(),
    path,
    start,
    end,
  };
}

/** フェンスの情報文字列に置ける字種 (remark-gfm の language クラスと同じ) */
const FLAG_RE = /^[A-Za-z0-9+#._-]+$/;

/**
 * パスから着色の言語指定を決める。拡張子 (無ければファイル名) を小文字にして返す。
 * starry-night は拡張子とファイル名のどちらも言語として解く。知らない名前は着色されないだけ。
 */
export function languageFlagForPath(path: string): string | undefined {
  const basename = path.slice(path.lastIndexOf('/') + 1);
  const dot = basename.lastIndexOf('.');
  const flag = (dot === -1 ? basename : basename.slice(dot + 1)).toLowerCase();
  return FLAG_RE.test(flag) ? flag : undefined;
}

/**
 * 行の列をコードフェンスに包む。フェンスは本文中の最長のバッククォート連続より 1 本長く
 * (最低 3 本) するので、本文がフェンスを閉じることはない。
 */
export function buildSnippetFence(lines: readonly string[], flag?: string): string {
  let longest = 0;
  for (const line of lines) {
    for (const run of line.match(/`+/g) ?? []) {
      longest = Math.max(longest, run.length);
    }
  }
  const fence = '`'.repeat(Math.max(3, longest + 1));
  return `${fence}${flag ?? ''}\n${lines.join('\n')}\n${fence}`;
}
