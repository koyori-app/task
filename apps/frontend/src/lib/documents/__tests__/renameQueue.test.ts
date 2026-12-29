import { QueryClient } from '@tanstack/vue-query';
import { flushPromises } from '@vue/test-utils';
import { beforeEach, describe, expect, it } from 'vitest';

import { enqueueRename } from '../renameQueue';

describe('enqueueRename', () => {
  let queryClient: QueryClient;
  let started: string[];

  beforeEach(() => {
    queryClient = new QueryClient();
    started = [];
  });

  /** 始まったら名前を記録し、返す関数を呼ぶまで済まない job を入れる */
  function enqueueHeld(name: string, fileKey = 't/f', client = queryClient) {
    let release!: () => void;
    const held = new Promise<void>((resolve) => (release = resolve));
    enqueueRename(client, fileKey, () => {
      started.push(name);
      return held;
    });
    return async () => {
      release();
      await flushPromises();
    };
  }

  it('同じ文書の job は、前の job が済んでから、入れた順に走る', async () => {
    const releaseA = enqueueHeld('A');
    const releaseB = enqueueHeld('B');
    enqueueHeld('C');
    await flushPromises();
    expect(started).toEqual(['A']);
    await releaseA();
    expect(started).toEqual(['A', 'B']);
    await releaseB();
    expect(started).toEqual(['A', 'B', 'C']);
  });

  it('別の文書と別の QueryClient の job は待たない', async () => {
    enqueueHeld('A');
    enqueueHeld('別の文書', 't/g');
    enqueueHeld('別の QueryClient', 't/f', new QueryClient());
    await flushPromises();
    expect(started).toEqual(['A', '別の文書', '別の QueryClient']);
  });

  it('job が失敗しても、後の job は走る', async () => {
    enqueueRename(queryClient, 't/f', () => Promise.reject(new Error('失敗')));
    enqueueHeld('B');
    await flushPromises();
    expect(started).toEqual(['B']);
  });
});
