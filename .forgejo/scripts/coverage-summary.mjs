// vitest の coverage-summary.json の合計を、PR のコメント用の Markdown の表にする。
// GitHub 側の davelosert/vitest-coverage-report-action は GitHub の API に書くので、
// Forgejo では合計の表だけをここで作り、.forgejo/scripts/pr-comment.mjs で書く。
//
// 使い方: node coverage-summary.mjs <coverage-summary.json>
import { readFileSync } from 'node:fs';

const icon = (pct) => (pct >= 80 ? '🟢' : pct >= 60 ? '🟡' : '🔴');

const { total } = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const rows = ['lines', 'statements', 'functions', 'branches'].map((key) => {
  const { pct, covered, total: all } = total[key];
  return `| ${icon(pct)} ${key} | ${pct}% | ${covered} / ${all} |`;
});

console.log(['## frontend の単体試験のカバレッジ', '', '| 区分 | 率 | 通った / 全体 |', '| --- | --- | --- |', ...rows].join('\n'));
