// PR に、印（tag）ごとに 1 つのコメントを書く。同じ印の自分のコメントがあれば本文を差し替える。
// GitHub 側で使っていた thollander/actions-comment-pull-request の comment-tag と同じ働きを、
// Forgejo の API（/api/v1）で行う。
//
// 使い方: node pr-comment.mjs <tag> <本文のファイル>
// 要る環境変数: FORGEJO_TOKEN（書き込みのできる自動トークン）、PR_NUMBER、
//   GITHUB_SERVER_URL・GITHUB_REPOSITORY（runner が入れる）
//
// fork からの PR では自動トークンが読み取りだけになるので、呼ぶ側で同じリポジトリの
// PR に限って呼ぶ。コメントを書けなくても検証の合否は変えないよう、呼ぶ段には
// continue-on-error を付ける。
import { readFileSync } from 'node:fs';

const [tag, bodyFile] = process.argv.slice(2);
const { FORGEJO_TOKEN, PR_NUMBER, GITHUB_SERVER_URL, GITHUB_REPOSITORY } = process.env;
if (!tag || !bodyFile || !FORGEJO_TOKEN || !GITHUB_SERVER_URL || !GITHUB_REPOSITORY || !/^\d+$/.test(PR_NUMBER ?? '')) {
  throw new Error('引数（tag と本文のファイル）と環境変数が足りない');
}

const api = `${GITHUB_SERVER_URL}/api/v1`;
const repo = `/repos/${GITHUB_REPOSITORY}`;
const marker = `<!-- pr-comment:${tag} -->`;
const body = `${marker}\n${readFileSync(bodyFile, 'utf8')}`;

async function call(method, path, payload) {
  const res = await fetch(`${api}${path}`, {
    method,
    headers: { Authorization: `token ${FORGEJO_TOKEN}`, 'Content-Type': 'application/json' },
    body: payload && JSON.stringify(payload),
  });
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${await res.text()}`);
  return res.json();
}

// この API はページを切らず全件を返す
const comments = await call('GET', `${repo}/issues/${PR_NUMBER}/comments`);
// 印は誰でもコメントの先頭に書けるので、このトークンの利用者が書いたコメントだけを書き直す
const me = await call('GET', '/user');
const existing = comments.find((c) => c.user?.id === me.id && c.body.startsWith(marker));
if (existing) {
  await call('PATCH', `${repo}/issues/comments/${existing.id}`, { body });
  console.log(`コメント ${existing.id} を書き直した`);
} else {
  await call('POST', `${repo}/issues/${PR_NUMBER}/comments`, { body });
  console.log('コメントを足した');
}
