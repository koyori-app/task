import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

// 説明の変更履歴を分割ペインだけに置き、詳細ページで使えなかった事がある。
// 詳細を出す両方の画面が履歴ボタンを置き、戻す操作を受けていることを源で確かめる。
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SRC_DIR = path.resolve(__dirname, '../../..');
const SCREENS = [
  'components/tasks/TaskDetailPane.vue',
  'pages/@tenant/projects/@projectKey/tasks/@taskId/+Page.vue',
];

describe('説明の変更履歴の使い所', () => {
  it.each(SCREENS)('%s は履歴ボタンを置き、@restore を受ける', (file) => {
    const source = fs.readFileSync(path.join(SRC_DIR, file), 'utf8');
    const tag = source.match(/<TaskDescriptionHistoryButton\b[^>]*>/)?.[0];
    expect(tag).toBeDefined();
    expect(tag).toMatch(/\s@restore="[^"]+"/);
  });
});
