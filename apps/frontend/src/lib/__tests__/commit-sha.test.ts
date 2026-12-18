import { readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { COMMIT_SHA } from '@/lib/commit-sha';

const openapi = JSON.parse(readFileSync(path.resolve(process.cwd(), 'openapi.json'), 'utf8'));

function hex(len: number): string {
  return '0123456789abcdef'.repeat(8).slice(0, len);
}

describe('COMMIT_SHA', () => {
  it('backend の規則（openapi の head_sha の pattern）と同じ字である', () => {
    const pattern = openapi.components.schemas.CreateReviewRequest.properties.head_sha.pattern;
    expect(COMMIT_SHA.source).toBe(pattern);
  });

  it('40 桁と 64 桁の小文字 16 進だけを受ける', () => {
    expect(COMMIT_SHA.test(hex(40))).toBe(true);
    expect(COMMIT_SHA.test(hex(64))).toBe(true);
    for (const len of [0, 7, 12, 39, 41, 63, 65, 104]) {
      expect(COMMIT_SHA.test(hex(len)), `${len} 桁`).toBe(false);
    }
    for (const sha of [
      hex(40).toUpperCase(),
      hex(64).toUpperCase(),
      `${hex(40)}\n`,
      ` ${hex(64)}`,
    ]) {
      expect(COMMIT_SHA.test(sha), JSON.stringify(sha)).toBe(false);
    }
  });
});
