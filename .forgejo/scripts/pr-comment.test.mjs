// pr-comment.mjs を、Forgejo の API を真似た手元のサーバーに向けて走らせる。
// 実行: node --test .forgejo/scripts/pr-comment.test.mjs
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const script = fileURLToPath(new URL('./pr-comment.mjs', import.meta.url));
const marker = '<!-- pr-comment:coverage -->';
const BOT = { id: -2, login: 'forgejo-actions' };
const OTHER = { id: 7, login: 'someone' };

// comments を返し、書き込みの要求を writes に記録するサーバーを立てて、スクリプトを 1 回走らせる
async function run(comments) {
  const writes = [];
  const server = createServer((req, res) => {
    let raw = '';
    req.on('data', (chunk) => (raw += chunk));
    req.on('end', () => {
      res.setHeader('Content-Type', 'application/json');
      if (req.method !== 'GET') {
        writes.push({ method: req.method, url: req.url, body: JSON.parse(raw).body });
        res.end('{}');
      } else if (req.url === '/api/v1/user') {
        res.end(JSON.stringify(BOT));
      } else {
        res.end(JSON.stringify(comments));
      }
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const bodyFile = join(mkdtempSync(join(tmpdir(), 'pr-comment-')), 'body.md');
  writeFileSync(bodyFile, '新しい本文\n');
  try {
    await promisify(execFile)(process.execPath, [script, 'coverage', bodyFile], {
      env: {
        ...process.env,
        FORGEJO_TOKEN: 'token',
        PR_NUMBER: '12',
        GITHUB_SERVER_URL: `http://127.0.0.1:${server.address().port}`,
        GITHUB_REPOSITORY: 'koyori-app/task',
      },
    });
  } finally {
    server.close();
  }
  return writes;
}

test('印で始まる他人のコメントは書き直さず、新しいコメントを足す', async () => {
  const writes = await run([{ id: 1, user: OTHER, body: `${marker}\n他人が書いた本文` }]);
  assert.deepEqual(writes, [
    { method: 'POST', url: '/api/v1/repos/koyori-app/task/issues/12/comments', body: `${marker}\n新しい本文\n` },
  ]);
});

test('他人のコメントが先にあっても、自分のコメントを書き直す', async () => {
  const writes = await run([
    { id: 1, user: OTHER, body: `${marker}\n他人が書いた本文` },
    { id: 2, user: BOT, body: `${marker}\n古い本文` },
  ]);
  assert.deepEqual(writes, [
    { method: 'PATCH', url: '/api/v1/repos/koyori-app/task/issues/comments/2', body: `${marker}\n新しい本文\n` },
  ]);
});

test('印のコメントが無ければ足す', async () => {
  const writes = await run([{ id: 3, user: BOT, body: '印の無いコメント' }]);
  assert.equal(writes.length, 1);
  assert.equal(writes[0].method, 'POST');
});
