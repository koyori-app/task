import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { classifyLink, clearTrustedHosts, isTrustedHost, trustHost } from '../external-link';

const BASE = 'https://task.example.com/acme/docs/1';
const KEY = 'external-link-trusted-hosts';

describe('classifyLink', () => {
  it('同じ origin の絶対 URL と相対パスは internal', () => {
    expect(classifyLink('https://task.example.com/acme', BASE)).toEqual({
      kind: 'internal',
      url: 'https://task.example.com/acme',
    });
    expect(classifyLink('/api/v1/drive/files/x/content', BASE)?.kind).toBe('internal');
    expect(classifyLink('../2', BASE)?.kind).toBe('internal');
  });

  it('サブドメイン・スキーム・ポートの違いは external で、host を返す', () => {
    expect(classifyLink('https://evil.task.example.com/', BASE)).toEqual({
      kind: 'external',
      url: 'https://evil.task.example.com/',
      host: 'evil.task.example.com',
    });
    expect(classifyLink('http://task.example.com/', BASE)?.kind).toBe('external');
    expect(classifyLink('https://task.example.com:8443/', BASE)).toMatchObject({
      kind: 'external',
      host: 'task.example.com:8443',
    });
  });

  it('mailto と tel は other', () => {
    expect(classifyLink('mailto:a@example.com', BASE)?.kind).toBe('other');
    expect(classifyLink('tel:+81-3-0000-0000', BASE)?.kind).toBe('other');
  });

  it('開けない scheme・空文字・解決できないものは null', () => {
    for (const href of [
      'javascript:alert(1)',
      ' JavaScript:alert(1)',
      'data:text/html,x',
      '',
      ' ',
      'http://[',
    ]) {
      expect(classifyLink(href, BASE)).toBeNull();
    }
  });

  it('IDN の host は punycode で返す', () => {
    expect(classifyLink('https://例え.jp/', BASE)).toMatchObject({ host: 'xn--r8jz45g.jp' });
  });
});

describe('確認を省く host', () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => vi.restoreAllMocks());

  it('覚えた host だけが真で、サブドメインは別', () => {
    expect(isTrustedHost('example.com')).toBe(false);
    trustHost('example.com');
    trustHost('example.com');
    expect(isTrustedHost('example.com')).toBe(true);
    expect(isTrustedHost('sub.example.com')).toBe(false);
    expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(['example.com']);
  });

  it('保存が壊れていても例外を出さず、文字列だけを読む', () => {
    for (const raw of ['{', '{"a":1}', '42', 'null']) {
      localStorage.setItem(KEY, raw);
      expect(isTrustedHost('example.com')).toBe(false);
    }
    localStorage.setItem(KEY, JSON.stringify([1, 'example.com', null]));
    expect(isTrustedHost('example.com')).toBe(true);
    trustHost('b.example');
    expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(['example.com', 'b.example']);
  });

  it('localStorage が投げても例外を出さない', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('denied');
    });
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota');
    });
    expect(isTrustedHost('example.com')).toBe(false);
    expect(() => trustHost('example.com')).not.toThrow();
  });

  it('clearTrustedHosts で空になる', () => {
    trustHost('example.com');
    clearTrustedHosts();
    expect(isTrustedHost('example.com')).toBe(false);
    expect(localStorage.getItem(KEY)).toBeNull();
  });
});
