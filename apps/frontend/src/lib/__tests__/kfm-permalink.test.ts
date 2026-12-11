// GitHub のパーマリンクをコードの抜粋として出す（URL の解釈、remark 層の emit、custom element の取得と差し込み）
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { renderDescription } from '../markup-renderer';
import { createKfmCodeElement, KFM_CODE_TAG } from '../rehype-kfm-code/element';
import {
  buildSnippetFence,
  KFM_PERMALINK_TAG,
  languageFlagForPath,
  parseGithubPermalink,
  parsePermalink,
} from '../remark-kfm-permalink';
import { createKfmPermalinkElement, SNIPPET_CACHE_TTL_MS } from '../remark-kfm-permalink/element';

const SHA = 'a3f92c1e7b81d4000000000000000000000000aa';
const BASE = `https://github.com/acme/backend/blob/${SHA}`;

describe('parseGithubPermalink', () => {
  it.each([
    [`${BASE}/src/a.rs#L3`, { path: 'src/a.rs', start: 3, end: 3 }],
    [`${BASE}/src/a.rs#L3-L10`, { path: 'src/a.rs', start: 3, end: 10 }],
    // 列は捨てる
    [`${BASE}/src/a.rs#L3C1-L10C5`, { path: 'src/a.rs', start: 3, end: 10 }],
    [`${BASE}/src/a.rs?plain=1#L1-L2`, { path: 'src/a.rs', start: 1, end: 2 }],
    // path は区分ごとに復号する
    [`${BASE}/docs/a%20b/c.md#L1`, { path: 'docs/a b/c.md', start: 1, end: 1 }],
    [
      `${BASE}/docs/%E6%97%A5%E6%9C%AC%E8%AA%9E.md#L2`,
      { path: 'docs/日本語.md', start: 2, end: 2 },
    ],
    [`${BASE}/Dockerfile#L7-L7`, { path: 'Dockerfile', start: 7, end: 7 }],
  ])('%s を読む', (href, expected) => {
    expect(parseGithubPermalink(href)).toEqual({
      owner: 'acme',
      repo: 'backend',
      sha: SHA,
      ...expected,
    });
  });

  it('path の上限は UTF-8 で 1,024 バイトちょうどまで', () => {
    // 3 バイト × 341 + 1 = 1,024
    const path = `${'あ'.repeat(341)}a`;
    expect(parseGithubPermalink(`${BASE}/${encodeURIComponent(path)}#L3`)?.path).toBe(path);
    expect(parseGithubPermalink(`${BASE}/${encodeURIComponent(`${path}a`)}#L3`)).toBeNull();
  });

  // GitHub の SHA-256 の repo（2026-12 から preview）のパーマリンクは 64 桁
  it('64 桁の SHA も読み、小文字にそろえる', () => {
    const sha256 = `${SHA}${SHA.slice(0, 24)}`;
    const href = `https://github.com/acme/backend/blob/${sha256.toUpperCase()}/src/a.rs#L3-L4`;
    expect(parseGithubPermalink(href)).toEqual({
      owner: 'acme',
      repo: 'backend',
      sha: sha256,
      path: 'src/a.rs',
      start: 3,
      end: 4,
    });
  });

  it('SHA は小文字にそろえる', () => {
    const href = `https://github.com/Acme/Back.end/blob/${SHA.toUpperCase()}/a.rs#L1`;
    expect(parseGithubPermalink(href)).toEqual({
      owner: 'Acme',
      repo: 'Back.end',
      sha: SHA,
      path: 'a.rs',
      start: 1,
      end: 1,
    });
  });

  it.each([
    ['ブランチ名', 'https://github.com/acme/backend/blob/main/src/a.rs#L3'],
    ['短縮 SHA', `https://github.com/acme/backend/blob/${SHA.slice(0, 7)}/src/a.rs#L3`],
    ['39 桁の SHA', `https://github.com/acme/backend/blob/${SHA.slice(0, 39)}/src/a.rs#L3`],
    ['41 桁の SHA', `https://github.com/acme/backend/blob/${SHA}a/src/a.rs#L3`],
    ['63 桁の SHA', `https://github.com/acme/backend/blob/${SHA}${SHA.slice(0, 23)}/src/a.rs#L3`],
    ['65 桁の SHA', `https://github.com/acme/backend/blob/${SHA}${SHA.slice(0, 25)}/src/a.rs#L3`],
    ['行の指定なし', `${BASE}/src/a.rs`],
    ['行でない fragment', `${BASE}/README.md#usage`],
    ['end < start', `${BASE}/src/a.rs#L10-L3`],
    ['L0', `${BASE}/src/a.rs#L0`],
    ['8 桁の行', `${BASE}/src/a.rs#L12345678`],
    ['http', `http://github.com/acme/backend/blob/${SHA}/src/a.rs#L3`],
    ['別ホスト', `https://gist.github.com/acme/backend/blob/${SHA}/src/a.rs#L3`],
    ['似たホスト', `https://github.com.example.com/acme/backend/blob/${SHA}/src/a.rs#L3`],
    ['ポートつき', `https://github.com:8443/acme/backend/blob/${SHA}/src/a.rs#L3`],
    ['認証情報つき', `https://user@github.com/acme/backend/blob/${SHA}/src/a.rs#L3`],
    ['.. を含む path', `${BASE}/src/../a.rs#L3`],
    ['符号化した ..', `${BASE}/src/%2e%2e/a.rs#L3`],
    ['符号化した /', `${BASE}/src%2Fa.rs/b#L3`],
    ['. の区分', `${BASE}/./a.rs#L3`],
    ['空の区分', `${BASE}/src//a.rs#L3`],
    ['壊れた符号化', `${BASE}/src/%E0%A4%A.rs#L3`],
    ['制御文字', `${BASE}/src/a%0A.rs#L3`],
    ['逆スラッシュ', `${BASE}/src\\a.rs#L3`],
    ['余分な query', `${BASE}/src/a.rs?plain=1&x=1#L3`],
    ['別の query', `${BASE}/src/a.rs?raw=true#L3`],
    ['blob でない', `https://github.com/acme/backend/tree/${SHA}/src#L3`],
    ['path なし', `https://github.com/acme/backend/blob/${SHA}#L3`],
    ['owner の字種', `https://github.com/-acme/backend/blob/${SHA}/a.rs#L3`],
    ['repo が ..', `https://github.com/acme/../blob/${SHA}/a.rs#L3`],
    ['長すぎる path', `${BASE}/${'a/'.repeat(600)}a.rs#L3`],
    // 400 文字だが UTF-8 で 1,200 バイト (backend と同じくバイトで数える)
    ['バイト数で長すぎる path', `${BASE}/${encodeURIComponent('あ'.repeat(400))}#L3`],
    ['URL でない', 'not a url'],
  ])('%s は null', (_label, href) => {
    expect(parseGithubPermalink(href)).toBeNull();
  });
});

describe('languageFlagForPath', () => {
  it.each([
    ['src/a.rs', 'rs'],
    ['Dockerfile', 'dockerfile'],
    ['a/b.C++', 'c++'],
    ['a.b/Makefile', 'makefile'],
    ['.github/workflows/ci.yml', 'yml'],
  ])('%s → %s', (path, flag) => {
    expect(languageFlagForPath(path)).toBe(flag);
  });

  it.each(['docs/日本語', 'a/b.c d', 'a/b.`', 'trailing.'])('%s は字種外で undefined', (path) => {
    expect(languageFlagForPath(path)).toBeUndefined();
  });
});

describe('parsePermalink', () => {
  const FORGEJO = `https://code.example/acme/backend/src/commit/${SHA}`;

  it('GitHub の /blob/ は host github で読む', () => {
    expect(parsePermalink(`${BASE}/src/a.rs#L3-L4`)).toEqual({
      host: 'github',
      hostUrl: 'https://github.com',
      owner: 'acme',
      repo: 'backend',
      sha: SHA,
      path: 'src/a.rs',
      start: 3,
      end: 4,
    });
  });

  it.each([
    [`${FORGEJO}/src/a.rs#L3-L10`, 'https://code.example', 'acme', 'backend', 'src/a.rs', 3, 10],
    [
      `${FORGEJO}/README.md?display=source#L2`,
      'https://code.example',
      'acme',
      'backend',
      'README.md',
      2,
      2,
    ],
    // サブパスに置いた instance: /src/commit/ の直前の 2 区分が owner / repo、その前が hostUrl
    [
      `https://example.org/git/o/n/src/commit/${SHA}/a.rs#L1`,
      'https://example.org/git',
      'o',
      'n',
      'a.rs',
      1,
      1,
    ],
    [
      `https://example.org/a/b/o/n/src/commit/${SHA}/a.rs#L1`,
      'https://example.org/a/b',
      'o',
      'n',
      'a.rs',
      1,
      1,
    ],
    [
      `https://code.example:3000/k.app/r_1/src/commit/${SHA}/a%20b/c.md#L5`,
      'https://code.example:3000',
      'k.app',
      'r_1',
      'a b/c.md',
      5,
      5,
    ],
    // owner が src・repo が commit でも、その後ろの /src/commit/{sha}/ を区切りにする
    [
      `https://code.example/src/commit/src/commit/${SHA}/a.rs#L1`,
      'https://code.example',
      'src',
      'commit',
      'a.rs',
      1,
      1,
    ],
  ])('%s を読む', (href, hostUrl, owner, repo, path, start, end) => {
    expect(parsePermalink(href)).toEqual({
      host: 'forgejo',
      hostUrl,
      owner,
      repo,
      sha: SHA,
      path,
      start,
      end,
    });
  });

  it('SHA は小文字にそろえる', () => {
    expect(parsePermalink(`${FORGEJO.replace(SHA, SHA.toUpperCase())}/a.rs#L1`)?.sha).toBe(SHA);
  });

  // Forgejo（Gitea 由来）も SHA-256 の repo を持てる。GitHub の経路と同じ規則（40 桁か 64 桁）で読む
  it('Forgejo の 64 桁の SHA も読み、小文字にそろえる', () => {
    const sha256 = `${SHA}${SHA.slice(0, 24)}`;
    const href = `https://code.example/acme/backend/src/commit/${sha256.toUpperCase()}/a.rs#L2`;
    expect(parsePermalink(href)).toMatchObject({ host: 'forgejo', sha: sha256, start: 2, end: 2 });
  });

  it.each([
    ['ブランチ名', 'https://code.example/acme/backend/src/branch/main/a.rs#L3'],
    ['commit にブランチ名', 'https://code.example/acme/backend/src/commit/main/a.rs#L3'],
    ['短縮 SHA', `https://code.example/acme/backend/src/commit/${SHA.slice(0, 7)}/a.rs#L3`],
    [
      '63 桁の SHA',
      `https://code.example/acme/backend/src/commit/${SHA}${SHA.slice(0, 23)}/a.rs#L3`,
    ],
    [
      '65 桁の SHA',
      `https://code.example/acme/backend/src/commit/${SHA}${SHA.slice(0, 25)}/a.rs#L3`,
    ],
    ['.. を含む path', `${FORGEJO}/src/../a.rs#L3`],
    ['符号化した ..', `${FORGEJO}/src/%2e%2e/a.rs#L3`],
    ['符号化した /', `${FORGEJO}/src%2Fa.rs#L3`],
    ['サブパスに ..', `https://example.org/git/../o/n/src/commit/${SHA}/a.rs#L1`],
    ['サブパスに符号化した文字', `https://example.org/g%2Fit/o/n/src/commit/${SHA}/a.rs#L1`],
    ['owner / repo が無い', `https://code.example/n/src/commit/${SHA}/a.rs#L1`],
    ['path なし', `${FORGEJO}#L3`],
    ['行の指定なし', `${FORGEJO}/a.rs`],
    ['GitHub 式の列', `${FORGEJO}/a.rs#L3C1`],
    ['end < start', `${FORGEJO}/a.rs#L10-L3`],
    ['L0', `${FORGEJO}/a.rs#L0`],
    ['http', `http://code.example/acme/backend/src/commit/${SHA}/a.rs#L3`],
    ['認証情報つき', `https://user@code.example/acme/backend/src/commit/${SHA}/a.rs#L3`],
    ['別の query', `${FORGEJO}/a.rs?raw=true#L3`],
    ['owner の字種', `https://code.example/-acme/backend/src/commit/${SHA}/a.rs#L3`],
    [
      'owner が長すぎる',
      `https://code.example/${'a'.repeat(41)}/backend/src/commit/${SHA}/a.rs#L3`,
    ],
    ['repo が ..', `https://code.example/acme/../src/commit/${SHA}/a.rs#L3`],
  ])('%s は null', (_label, href) => {
    expect(parsePermalink(href)).toBeNull();
  });

  /** 種つきの擬似乱数 (mulberry32)。落ちた試験を同じ入力で再現できるようにする */
  function random(seed: number): () => number {
    let state = seed;
    return () => {
      state = (state + 0x6d2b79f5) | 0;
      let t = Math.imul(state ^ (state >>> 15), 1 | state);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  it('組み立てた URL を読むと元の値に戻り、壊した URL は読まない (乱数の突き合わせ)', () => {
    const next = random(667);
    const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!;
    const word = (chars: string, min: number, max: number) =>
      Array.from({ length: min + Math.floor(next() * (max - min + 1)) }, () =>
        pick([...chars]),
      ).join('');
    const alnum = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789';
    for (let i = 0; i < 500; i += 1) {
      const host = `${word('abcdefghij', 1, 8)}.example${next() < 0.3 ? `:${1 + Math.floor(next() * 65535)}` : ''}`;
      const prefix = Array.from({ length: Math.floor(next() * 3) }, () =>
        word(`${alnum}._~-`, 1, 6),
      ).filter((part) => part !== '.' && part !== '..');
      const owner = pick([...alnum]) + word(`${alnum}._-`, 0, 39);
      const repo = word(`${alnum}._-`, 1, 20);
      const sha = word('0123456789abcdef', 40, 40);
      const segments = Array.from({ length: 1 + Math.floor(next() * 3) }, () =>
        word(`${alnum}._- あ日`, 1, 8),
      ).filter((segment) => segment !== '.' && segment !== '..');
      const start = 1 + Math.floor(next() * 9_999);
      const end = start + Math.floor(next() * 100);
      if (repo === '.' || repo === '..' || segments.length === 0) continue;
      const base = ['https:/', host, ...prefix, owner, repo, 'src', 'commit', sha].join('/');
      const encoded = segments.map(encodeURIComponent).join('/');
      const href = `${base}/${encoded}#L${start}-L${end}`;
      expect(parsePermalink(href), href).toEqual({
        host: 'forgejo',
        hostUrl: ['https:/', host, ...prefix].join('/'),
        owner,
        repo,
        sha,
        path: segments.join('/'),
        start,
        end,
      });

      // 1 か所だけ壊す: path に ..・符号化した ..・SHA を 1 桁削る・行を 0 / 逆順にする
      const broken = pick([
        `${base}/${encoded}/..#L${start}`,
        `${base}/%2e%2e/${encoded}#L${start}`,
        `${base.slice(0, -1)}/${encoded}#L${start}`,
        `${base}/${encoded}#L0`,
        `${base}/${encoded}#L${end + 1}-L${start}`,
      ]);
      expect(parsePermalink(broken), broken).toBeNull();
    }
  });
});

describe('parsePermalink (GitLab)', () => {
  const PROJECT = 'https://code.example/group/app';
  const GITLAB = `${PROJECT}/-/blob/${SHA}`;
  const gitlab = (projectUrl: string, path: string, start: number, end: number, sha = SHA) => ({
    host: 'gitlab',
    projectUrl,
    sha,
    path,
    start,
    end,
  });

  it.each([
    ['範囲', `${GITLAB}/src/a.rs#L1-5`, gitlab(PROJECT, 'src/a.rs', 1, 5)],
    ['1 行', `${GITLAB}/README.md#L3`, gitlab(PROJECT, 'README.md', 3, 3)],
    [
      '入れ子の group とサブパス (境は割らずに渡す)',
      `https://example.org:8443/gitlab/g.1/s_2/app/-/blob/${SHA}/a.rs#L1`,
      gitlab('https://example.org:8443/gitlab/g.1/s_2/app', 'a.rs', 1, 1),
    ],
    ['符号化した path', `${GITLAB}/a%20b/%E6%97%A5.md#L2-2`, gitlab(PROJECT, 'a b/日.md', 2, 2)],
    ['字として %2F を持つファイル名', `${GITLAB}/a%252Fb.md#L1`, gitlab(PROJECT, 'a%2Fb.md', 1, 1)],
    // 最初の /-/blob/{sha}/ を区切りにする
    [
      'path の中の /-/blob/',
      `${GITLAB}/x/y/-/blob/${SHA}/a.rs#L1`,
      gitlab(PROJECT, `x/y/-/blob/${SHA}/a.rs`, 1, 1),
    ],
    [
      '64 桁の SHA (小文字にそろえる)',
      `${PROJECT}/-/blob/${`${SHA}${SHA.slice(0, 24)}`.toUpperCase()}/a.rs#L1`,
      gitlab(PROJECT, 'a.rs', 1, 1, `${SHA}${SHA.slice(0, 24)}`),
    ],
  ])('%s を読む', (_label, href, expected) => {
    expect(parsePermalink(href)).toEqual(expected);
  });

  it.each([
    ['ブランチ名', `${PROJECT}/-/blob/main/a.rs#L3`],
    ['短縮 SHA', `${PROJECT}/-/blob/${SHA.slice(0, 7)}/a.rs#L3`],
    ['39 桁', `${PROJECT}/-/blob/${SHA.slice(0, 39)}/a.rs#L3`],
    ['41 桁', `${PROJECT}/-/blob/${SHA}a/a.rs#L3`],
    ['63 桁', `${PROJECT}/-/blob/${SHA}${SHA.slice(0, 23)}/a.rs#L3`],
    ['65 桁', `${PROJECT}/-/blob/${SHA}${SHA.slice(0, 25)}/a.rs#L3`],
    ['/-/ の無い旧い形', `${PROJECT}/blob/${SHA}/a.rs#L3`],
    ['blob でない', `${PROJECT}/-/raw/${SHA}/a.rs#L3`],
    ['プロジェクトだけ (名前空間なし)', `https://code.example/app/-/blob/${SHA}/a.rs#L3`],
    ['.. を含む path', `${GITLAB}/src/../a.rs#L3`],
    ['符号化した ..', `${GITLAB}/src/%2e%2e/a.rs#L3`],
    ['符号化した /', `${GITLAB}/src%2Fa.rs#L3`],
    ['名前空間に ..', `https://code.example/group/../app/-/blob/${SHA}/a.rs#L3`],
    ['名前空間に符号化した /', `https://code.example/group%2Fsub/app/-/blob/${SHA}/a.rs#L3`],
    ['空の区分', `https://code.example/group//app/-/blob/${SHA}/a.rs#L3`],
    ['path なし', `${GITLAB}#L3`],
    ['行の指定なし', `${GITLAB}/a.rs`],
    ['GitHub・Forgejo 式の範囲', `${GITLAB}/a.rs#L1-L5`],
    ['end < start', `${GITLAB}/a.rs#L5-1`],
    ['L0', `${GITLAB}/a.rs#L0`],
    ['query つき', `${GITLAB}/a.rs?ref_type=heads#L3`],
    ['http', `${GITLAB.replace('https', 'http')}/a.rs#L3`],
    ['認証情報つき', `${GITLAB.replace('https://', 'https://user@')}/a.rs#L3`],
  ])('%s は null', (_label, href) => {
    expect(parsePermalink(href)).toBeNull();
  });

  it('GitHub と Forgejo の形は、/-/blob/ を含んでいても今までどおりに読む', () => {
    expect(parsePermalink(`${BASE}/-/blob/${SHA}/a.rs#L1`)).toMatchObject({
      host: 'github',
      path: `-/blob/${SHA}/a.rs`,
    });
    const forgejo = `https://code.example/o/n/src/commit/${SHA}/x/-/blob/${SHA}/a.rs#L1`;
    expect(parsePermalink(forgejo)).toMatchObject({
      host: 'forgejo',
      hostUrl: 'https://code.example',
      path: `x/-/blob/${SHA}/a.rs`,
    });
  });
});

describe('remark-kfm-permalink (SSR / remark 層)', () => {
  const url = `${BASE}/src/a.rs#L3-L10`;

  /** 描画結果の中の kfm-permalink 要素（無ければ空） */
  function permalinksOf(html: string): HTMLElement[] {
    const template = document.createElement('template');
    template.innerHTML = html;
    return Array.from(template.content.querySelectorAll<HTMLElement>(KFM_PERMALINK_TAG));
  }

  it('段落が URL だけなら <kfm-permalink> がリンクを包む (属性は出さない)', async () => {
    const html = await renderDescription(`前の段落\n\n${url}\n\n後の段落`);
    const [permalink, ...rest] = permalinksOf(html);
    expect(rest).toHaveLength(0);
    expect(permalink?.attributes).toHaveLength(0);
    const link = permalink?.querySelector(':scope > a');
    expect(link?.getAttribute('href')).toBe(url);
    expect(link?.textContent).toBe(url);
    // 段落の <p> は残らない (kfm-permalink が段落の位置に入る)
    expect(permalink?.parentElement).toBeNull();
    expect(html).toContain('<p>前の段落</p>');
  });

  it.each([
    ['<URL> の autolink', `<${url}>`],
    ['リスト項目の中', `- 項目\n\n  ${url}\n`],
    ['引用の中', `> ${url}`],
    ['?plain=1 つき', `${BASE}/README.md?plain=1#L1-L2`],
    ['Forgejo の /src/commit/', `https://example.org/git/o/n/src/commit/${SHA}/a.rs#L1-L2`],
  ])('%s でも抜粋にする', async (_label, source) => {
    expect(permalinksOf(await renderDescription(source))).toHaveLength(1);
  });

  it('タスクリストの項目でも、2 つ目以降の段落は抜粋にする (チェックボックスは先頭の段落に残る)', async () => {
    const html = await renderDescription(`- [ ] 確認する\n\n  ${url}\n`);
    expect(permalinksOf(html)).toHaveLength(1);
    const template = document.createElement('template');
    template.innerHTML = html;
    expect(template.content.querySelector('li > p > input[type="checkbox"]')).not.toBeNull();
  });

  it('comment profile でも同じ', async () => {
    const html = await renderDescription(`一行目\n二行目\n\n${url}`, { profile: 'comment' });
    expect(permalinksOf(html)).toHaveLength(1);
    expect(html).toContain('<br>');
  });

  it.each([
    ['[文字](URL)', `[ここ](${url})`],
    ['文中の URL', `ここを見て ${url} ください`],
    ['同じ段落に 2 つ', `${url} ${url}`],
    ['改行で続く文', `${url}\n続きの文`],
    ['ブランチ名の URL', 'https://github.com/acme/backend/blob/main/src/a.rs#L3'],
    ['行の指定が無い URL', `${BASE}/src/a.rs`],
    ['コードフェンスの中', `\`\`\`\n${url}\n\`\`\``],
    ['インラインコードの中', `\`${url}\``],
    ['見出し', `# ${url}`],
    ['タスクリストの項目', `- [ ] ${url}`],
    ['チェック済みのタスクリストの項目', `- [x] ${url}`],
  ])('%s は抜粋にしない (リンク・文字のまま)', async (_label, source) => {
    const html = await renderDescription(source);
    expect(html).not.toContain(KFM_PERMALINK_TAG);
  });

  it('本文に生で書いた <kfm-permalink> は要素にならず文字として出る', async () => {
    const html = await renderDescription(
      `<kfm-permalink data-kfm-permalink="rendered"><a href="${url}">x</a></kfm-permalink>`,
    );
    expect(permalinksOf(html)).toHaveLength(0);
    expect(html).toContain('&lt;kfm-permalink');
  });
});

describe('buildSnippetFence (描画器との突き合わせ)', () => {
  it('バッククォートの連続より長いフェンスで包む', () => {
    expect(buildSnippetFence(['a'], 'rs')).toBe('```rs\na\n```');
    expect(buildSnippetFence(['a'])).toBe('```\na\n```');
    expect(buildSnippetFence(['```', 'x ````` y'], 'md')).toBe('``````md\n```\nx ````` y\n``````');
  });

  /** 種を固定した擬似乱数 (mulberry32)。試験を決定的にする */
  function createRandom(seed: number): () => number {
    let state = seed;
    return () => {
      state = (state + 0x6d2b79f5) | 0;
      let t = Math.imul(state ^ (state >>> 15), 1 | state);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  it('どんな行の列でも、描画した行が入力と一致する (フェンスが破れない)', async () => {
    const random = createRandom(482);
    // Markdown の構文になる字 (フェンス・見出し・引用・リスト・HTML) と空白に寄せる
    const alphabet = ['`', '`', '`', '~', '~', '#', '>', '-', ' ', ' ', 'a', '<', '&', '*', '\\'];
    const pick = (max: number) => Math.floor(random() * max);
    for (let round = 0; round < 300; round += 1) {
      const lines = Array.from({ length: 1 + pick(6) }, () =>
        // 4 回に 1 回は空行 (先頭・末尾の空行を含む)
        pick(4) === 0
          ? ''
          : Array.from({ length: 1 + pick(8) }, () => alphabet[pick(alphabet.length)]).join(''),
      );
      const html = await renderDescription(buildSnippetFence(lines, 'ts'), { scope: 'permalink' });
      const template = document.createElement('template');
      template.innerHTML = html;
      const rendered = Array.from(template.content.querySelectorAll('.pl-line')).map((line) =>
        (line.textContent ?? '').replace(/\n$/, ''),
      );
      expect(rendered, JSON.stringify(lines)).toEqual(lines);
      // 抜粋の外へ漏れた要素が無い (描画結果は kfm-code 1 つだけ)
      expect(template.content.children).toHaveLength(1);
      expect(template.content.firstElementChild?.localName).toBe('kfm-code');
    }
  }, 60_000);
});

describe('KfmPermalinkElement (client 層)', () => {
  beforeAll(() => {
    if (customElements.get(KFM_PERMALINK_TAG) === undefined) {
      customElements.define(KFM_PERMALINK_TAG, createKfmPermalinkElement());
    }
    if (customElements.get(KFM_CODE_TAG) === undefined) {
      customElements.define(KFM_CODE_TAG, createKfmCodeElement());
    }
  });

  afterEach(() => {
    document.body.innerHTML = '';
    vi.unstubAllGlobals();
  });

  /** 抜粋は module の中で覚えられるので、試験ごとに別の SHA を使う */
  let shaSequence = 0;
  function nextSha(): string {
    shaSequence += 1;
    return shaSequence.toString(16).padStart(40, '0');
  }

  function permalinkUrl(sha: string, fragment: string): string {
    return `https://github.com/acme/backend/blob/${sha}/src/a.rs${fragment}`;
  }

  /** SSR 出力相当の light DOM で接続する */
  function mount(href: string): HTMLElement {
    const element = document.createElement(KFM_PERMALINK_TAG);
    const link = document.createElement('a');
    link.href = href;
    link.textContent = href;
    element.append(link);
    document.body.append(element);
    return element;
  }

  function json(status: number, body: unknown): Response {
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  function snippetBody(sha: string, startLine: number, lines: string[], truncated = false) {
    return {
      repo_owner: 'acme',
      repo_name: 'backend',
      sha,
      path: 'src/a.rs',
      start_line: startLine,
      end_line: startLine + lines.length - 1,
      lines,
      truncated,
    };
  }

  type Handler = (url: string, init?: RequestInit) => Response | Promise<Response>;

  /** 抜粋と着色の口を差し替える。返すのは受けた URL の列 */
  function stubFetch(snippet: Handler, highlight: Handler): string[] {
    const calls: string[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push(url);
        if (url.startsWith('/api/v1/github/snippet?')) return snippet(url, init);
        if (url === '/internal/render-description') return highlight(url, init);
        throw new Error(`unexpected fetch: ${url}`);
      }),
    );
    return calls;
  }

  /** 着色の口の代わりに、本番と同じ描画器で送られた本文を描く */
  const renderHighlight: Handler = async (_url, init) => {
    const { description, scope } = JSON.parse(String(init?.body)) as {
      description: string;
      scope: string;
    };
    return json(200, { html: await renderDescription(description, { scope }) });
  };

  function linesOf(element: HTMLElement): string[] {
    return Array.from(element.querySelectorAll('.pl-line')).map((line) => line.textContent ?? '');
  }

  it('抜粋が取れたら、ヘッダ (path・行・SHA 7 桁) と着色済みの kfm-code に差し替える', async () => {
    const sha = nextSha();
    const href = permalinkUrl(sha, '#L3-L4');
    const calls = stubFetch(
      () => json(200, snippetBody(sha, 3, ['fn main() {', '}'])),
      renderHighlight,
    );
    const element = mount(href);
    await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));

    // HTTP キャッシュを使わせない (応答は利用者で変わる)
    expect(vi.mocked(fetch).mock.calls[0]?.[1]).toMatchObject({ cache: 'no-store' });
    // backend へは分解した値を送る
    const query = new URL(calls[0] ?? '', 'http://localhost').searchParams;
    expect(Object.fromEntries(query)).toEqual({
      owner: 'acme',
      repo: 'backend',
      sha,
      path: 'src/a.rs',
      start: '3',
      end: '4',
    });

    const path = element.querySelector<HTMLAnchorElement>('.kfm-permalink-header > a');
    expect(path?.className).toBe('kfm-permalink-path');
    expect(path?.getAttribute('href')).toBe(href);
    expect(path?.textContent).toBe('acme/backend/src/a.rs');
    expect(element.querySelector('.kfm-permalink-range')?.textContent).toBe(
      `3〜4 行目・${sha.slice(0, 7)}`,
    );

    const code = element.querySelector<HTMLElement>(':scope > kfm-code');
    expect(code?.dataset.lang).toBe('rs');
    expect(linesOf(element)).toEqual(['fn main() {\n', '}\n']);
    // 着色されている (starry-night の class が付く)
    expect(code?.querySelector('.pl-k')).not.toBeNull();
    // 行番号は抜粋の最初の行から
    expect(code?.querySelector<HTMLElement>('pre > code')?.style.counterReset).toBe(
      'kfm-code-line 2',
    );
    // 元のリンクは残さない (ヘッダのリンクに替わる)
    expect(element.querySelectorAll('a')).toHaveLength(1);
    // コピーのボタンは差し込んだ kfm-code が自分で足す
    expect(code?.querySelector('.kfm-code-copy')).not.toBeNull();
  });

  it('Forgejo のパーマリンクは /api/v1/forgejo/snippet に host_url つきで取りに行く', async () => {
    const sha = nextSha();
    const href = `https://example.org/git/o/n/src/commit/${sha}/src/a.rs#L3`;
    const calls: string[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push(url);
        if (url.startsWith('/api/v1/forgejo/snippet?')) {
          return json(200, { ...snippetBody(sha, 3, ['ok']), repo_owner: 'o', repo_name: 'n' });
        }
        if (url === '/internal/render-description') return renderHighlight(url, init);
        throw new Error(`unexpected fetch: ${url}`);
      }),
    );
    const element = mount(href);
    await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));

    expect(vi.mocked(fetch).mock.calls[0]?.[1]).toMatchObject({ cache: 'no-store' });
    const query = new URL(calls[0] ?? '', 'http://localhost').searchParams;
    expect(Object.fromEntries(query)).toEqual({
      host_url: 'https://example.org/git',
      owner: 'o',
      repo: 'n',
      sha,
      path: 'src/a.rs',
      start: '3',
      end: '3',
    });
    expect(element.querySelector('.kfm-permalink-path')?.textContent).toBe('o/n/src/a.rs');
    expect(linesOf(element)).toEqual(['ok\n']);
  });

  it('GitLab のパーマリンクは /api/v1/gitlab/snippet に project_url で取りに行き、見出しは応答の名前を出す', async () => {
    const sha = nextSha();
    const href = `https://example.org/gitlab/group/sub/app/-/blob/${sha}/src/a.rs#L3-4`;
    const calls: string[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push(url);
        if (url.startsWith('/api/v1/gitlab/snippet?')) {
          return json(200, {
            ...snippetBody(sha, 3, ['a', 'b']),
            repo_owner: 'group/sub',
            repo_name: 'app',
          });
        }
        if (url === '/internal/render-description') return renderHighlight(url, init);
        throw new Error(`unexpected fetch: ${url}`);
      }),
    );
    const element = mount(href);
    await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));

    expect(vi.mocked(fetch).mock.calls[0]?.[1]).toMatchObject({ cache: 'no-store' });
    const query = new URL(calls[0] ?? '', 'http://localhost').searchParams;
    expect(Object.fromEntries(query)).toEqual({
      project_url: 'https://example.org/gitlab/group/sub/app',
      sha,
      path: 'src/a.rs',
      start: '3',
      end: '4',
    });
    // サブパス (/gitlab) は名前空間に入らない
    expect(element.querySelector('.kfm-permalink-path')?.textContent).toBe(
      'group/sub/app/src/a.rs',
    );
    expect(linesOf(element)).toEqual(['a\n', 'b\n']);
  });

  it('1 行の抜粋と、打ち切られた抜粋の行の表示', async () => {
    const single = nextSha();
    const long = nextSha();
    stubFetch(
      (url) =>
        url.includes(single)
          ? json(200, snippetBody(single, 7, ['one']))
          : json(200, snippetBody(long, 1, ['a', 'b', 'c'], true)),
      renderHighlight,
    );
    const one = mount(permalinkUrl(single, '#L7'));
    const cut = mount(permalinkUrl(long, '#L1-L900'));
    await vi.waitFor(() => {
      expect(one.dataset.kfmPermalink).toBe('rendered');
      expect(cut.dataset.kfmPermalink).toBe('rendered');
    });
    expect(one.querySelector('.kfm-permalink-range')?.textContent).toBe(
      `7 行目・${single.slice(0, 7)}`,
    );
    expect(cut.querySelector('.kfm-permalink-range')?.textContent).toBe(
      `1〜900 行目・${long.slice(0, 7)}（先頭 3 行）`,
    );
  });

  it('抜粋が 404 ならリンクをそのまま残す (対照: 200 なら差し替わる)', async () => {
    const denied = nextSha();
    const allowed = nextSha();
    const calls = stubFetch(
      (url) =>
        url.includes(denied)
          ? json(404, { type: 'not-found' })
          : json(200, snippetBody(allowed, 1, ['ok'])),
      renderHighlight,
    );
    const href = permalinkUrl(denied, '#L1');
    const refused = mount(href);
    const shown = mount(permalinkUrl(allowed, '#L1'));
    await vi.waitFor(() => {
      expect(refused.dataset.kfmPermalink).toBe('unavailable');
      expect(shown.dataset.kfmPermalink).toBe('rendered');
    });
    expect(refused.children).toHaveLength(1);
    expect(refused.querySelector(':scope > a')?.getAttribute('href')).toBe(href);
    expect(refused.textContent).toBe(href);
    // 取れなかった抜粋は着色へ送らない
    expect(calls.filter((url) => url === '/internal/render-description')).toHaveLength(1);
    expect(linesOf(shown)).toEqual(['ok\n']);
  });

  it.each([
    ['500', () => json(500, {})],
    ['401', () => new Response('Unauthorized', { status: 401 })],
    ['html が null', () => json(200, { html: null })],
    ['kfm-code を含まぬ HTML', () => json(200, { html: '<p>x</p>' })],
    [
      '通信の失敗',
      () => {
        throw new TypeError('network');
      },
    ],
  ] satisfies [string, Handler][])(
    '着色が %s のときは無着色で出し、行を HTML として解釈しない',
    async (_label, highlight) => {
      const sha = nextSha();
      const lines = ['<img src=x onerror="alert(1)">', 'a < b && c > d', ''];
      stubFetch(() => json(200, snippetBody(sha, 10, lines)), highlight);
      const element = mount(permalinkUrl(sha, '#L10-L12'));
      await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));

      expect(linesOf(element)).toEqual(lines.map((line) => `${line}\n`));
      expect(element.querySelector('img')).toBeNull();
      expect(element.querySelector('p')).toBeNull();
      const code = element.querySelector<HTMLElement>(':scope > kfm-code > pre > code');
      expect(code?.style.counterReset).toBe('kfm-code-line 9');
      expect(element.querySelector('.kfm-permalink-range')?.textContent).toBe(
        `10〜12 行目・${sha.slice(0, 7)}`,
      );
    },
  );

  it('SSR の実出力 (リンクの先頭に favicon の img) から接続しても、ヘッダに img を残さない', async () => {
    const sha = nextSha();
    const href = permalinkUrl(sha, '#L1');
    stubFetch(() => json(200, snippetBody(sha, 1, ['x'])), renderHighlight);
    const host = document.createElement('div');
    host.innerHTML = await renderDescription(href);
    // 前提: SSR の出力はリンクの中に favicon を持つ
    expect(host.querySelector(`${KFM_PERMALINK_TAG} > a > img`)).not.toBeNull();
    document.body.append(host);
    const element = host.querySelector<HTMLElement>(KFM_PERMALINK_TAG);
    await vi.waitFor(() => expect(element?.dataset.kfmPermalink).toBe('rendered'));
    expect(element?.querySelector('img')).toBeNull();
    expect(element?.querySelector('.kfm-permalink-path')?.textContent).toBe(
      'acme/backend/src/a.rs',
    );
    expect(element?.querySelector('.kfm-permalink-path')?.getAttribute('href')).toBe(href);
  });

  it('行の途中に \\r がある抜粋は、着色後の行数が合わないので無着色で出す (行番号をずらさない)', async () => {
    const sha = nextSha();
    const lines = ['const a = 1;\rconst b = 2;', 'const c = 3;'];
    stubFetch(() => json(200, snippetBody(sha, 5, lines)), renderHighlight);
    const element = mount(permalinkUrl(sha, '#L5-L6'));
    await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));
    // 行は 2 つのまま (着色した HTML は 3 行になるので使わない)
    expect(linesOf(element)).toEqual(lines.map((line) => `${line}\n`));
    expect(element.querySelector('.pl-k')).toBeNull();
  });

  it('覚えた抜粋は 5 分で期限が切れ、次の表示は backend の認可を通り直す', async () => {
    // 期限は取得を始めた時刻から壁時計で数え、覚えた抜粋を使うかは接続の時点で決まる。
    // 時刻は絶対値で据える (偽の時計の下では vi.waitFor が待つたびに時計を進める)
    vi.useFakeTimers({ toFake: ['Date'] });
    // 単調な時計は止めておく (スリープの間に進まない環境と同じ)。これに頼る実装は期限が切れない
    const monotonic = vi.spyOn(performance, 'now').mockReturnValue(1_000);
    try {
      const sha = nextSha();
      let allowed = true;
      const calls = stubFetch(
        () => (allowed ? json(200, snippetBody(sha, 1, ['x'])) : json(404, {})),
        renderHighlight,
      );
      const href = permalinkUrl(sha, '#L1');
      const snippetCalls = () => calls.filter((url) => url.startsWith('/api/v1/github/snippet?'));
      const startedAt = new Date('2026-11-17T00:00:00Z').getTime();
      vi.setSystemTime(startedAt);
      const first = mount(href);
      await vi.waitFor(() => expect(first.dataset.kfmPermalink).toBe('rendered'));

      // 権限を外された後も、期限の内側の新しい表示は覚えた抜粋を使う (取りに行かない)
      allowed = false;
      vi.setSystemTime(startedAt + SNIPPET_CACHE_TTL_MS - 1);
      const within = mount(href);
      await vi.waitFor(() => expect(within.dataset.kfmPermalink).toBe('rendered'));
      expect(snippetCalls()).toHaveLength(1);

      // 期限を過ぎた新しい表示は取り直し、404 ならリンクのままになる
      vi.setSystemTime(startedAt + SNIPPET_CACHE_TTL_MS);
      const after = mount(href);
      await vi.waitFor(() => expect(after.dataset.kfmPermalink).toBe('unavailable'));
      expect(snippetCalls()).toHaveLength(2);
      expect(after.querySelector(':scope > a')?.getAttribute('href')).toBe(href);
      expect(after.querySelector('kfm-code')).toBeNull();
    } finally {
      monotonic.mockRestore();
      vi.useRealTimers();
    }
  });

  it('壁時計が取得の開始より前へ巻き戻ったら、覚えた抜粋を使わず取り直す', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      const sha = nextSha();
      const calls = stubFetch(() => json(200, snippetBody(sha, 1, ['x'])), renderHighlight);
      const href = permalinkUrl(sha, '#L1');
      const startedAt = new Date('2026-11-17T00:00:00Z').getTime();
      vi.setSystemTime(startedAt);
      const first = mount(href);
      await vi.waitFor(() => expect(first.dataset.kfmPermalink).toBe('rendered'));

      vi.setSystemTime(startedAt - 60 * 60 * 1000);
      const rewound = mount(href);
      await vi.waitFor(() => expect(rewound.dataset.kfmPermalink).toBe('rendered'));
      expect(calls.filter((url) => url.startsWith('/api/v1/github/snippet?'))).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('同じパーマリンクが 2 つあっても、抜粋の取得は 1 回', async () => {
    const sha = nextSha();
    const calls = stubFetch(() => json(200, snippetBody(sha, 1, ['x'])), renderHighlight);
    const first = mount(permalinkUrl(sha, '#L1'));
    const second = mount(permalinkUrl(sha, '#L1'));
    await vi.waitFor(() => {
      expect(first.dataset.kfmPermalink).toBe('rendered');
      expect(second.dataset.kfmPermalink).toBe('rendered');
    });
    expect(calls.filter((url) => url.startsWith('/api/v1/github/snippet?'))).toHaveLength(1);
    expect(calls.filter((url) => url === '/internal/render-description')).toHaveLength(1);
    // 2 つとも自分の kfm-code を持つ (同じノードを取り合わない)
    expect(linesOf(first)).toEqual(['x\n']);
    expect(linesOf(second)).toEqual(['x\n']);
  });

  it('失敗した取得は覚えず、次の表示で取り直す', async () => {
    const sha = nextSha();
    let allowed = false;
    const calls = stubFetch(
      () => (allowed ? json(200, snippetBody(sha, 1, ['x'])) : json(404, {})),
      renderHighlight,
    );
    const first = mount(permalinkUrl(sha, '#L1'));
    await vi.waitFor(() => expect(first.dataset.kfmPermalink).toBe('unavailable'));
    allowed = true;
    const second = mount(permalinkUrl(sha, '#L1'));
    await vi.waitFor(() => expect(second.dataset.kfmPermalink).toBe('rendered'));
    expect(calls.filter((url) => url.startsWith('/api/v1/github/snippet?'))).toHaveLength(2);
  });

  it('取得の途中で切断されたら、解決しても DOM を触らない', async () => {
    const sha = nextSha();
    let release: (response: Response) => void = () => undefined;
    const gate = new Promise<Response>((resolve) => {
      release = resolve;
    });
    const calls = stubFetch(() => gate, renderHighlight);
    const href = permalinkUrl(sha, '#L1');
    const element = mount(href);
    await vi.waitFor(() => expect(calls).toHaveLength(1));
    element.remove();
    release(json(200, snippetBody(sha, 1, ['x'])));
    // 着色まで終わるのを待つ (取得の続きが全部流れた後で見る)
    await vi.waitFor(() => expect(calls).toContain('/internal/render-description'));
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(element.dataset.kfmPermalink).toBeUndefined();
    expect(element.children).toHaveLength(1);
    expect(element.querySelector(':scope > a')?.getAttribute('href')).toBe(href);

    // 対照: つなぎ直せば描かれる (覚えた抜粋を使い、取り直さない)
    document.body.append(element);
    await vi.waitFor(() => expect(element.dataset.kfmPermalink).toBe('rendered'));
    expect(calls.filter((url) => url.startsWith('/api/v1/github/snippet?'))).toHaveLength(1);
  });

  it('パーマリンクでないリンクを包んでいても何もしない', async () => {
    const calls = stubFetch(
      () => json(200, {}),
      () => json(200, {}),
    );
    const element = mount('https://github.com/acme/backend/blob/main/src/a.rs#L1');
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(calls).toHaveLength(0);
    expect(element.dataset.kfmPermalink).toBeUndefined();
    expect(element.children).toHaveLength(1);
  });
});
