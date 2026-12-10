import { afterEach, describe, expect, it, vi } from 'vitest';
import { runWhenIdle } from '../run-when-idle';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('runWhenIdle', () => {
  it('requestIdleCallback があれば idle で走らせ、取り消せる', () => {
    const callbacks = new Map<number, () => void>();
    let next = 1;
    vi.stubGlobal('requestIdleCallback', (cb: () => void) => {
      callbacks.set(next, cb);
      return next++;
    });
    vi.stubGlobal('cancelIdleCallback', (id: number) => callbacks.delete(id));
    const task = vi.fn();
    runWhenIdle(task);
    const cancel = runWhenIdle(task);
    cancel();
    expect(task).not.toHaveBeenCalled();
    for (const cb of callbacks.values()) cb();
    expect(task).toHaveBeenCalledTimes(1);
  });

  it('requestIdleCallback が無ければ setTimeout で代え、取り消せる', () => {
    vi.stubGlobal('requestIdleCallback', undefined);
    vi.useFakeTimers();
    const task = vi.fn();
    runWhenIdle(task);
    runWhenIdle(task)();
    expect(task).not.toHaveBeenCalled();
    vi.runAllTimers();
    expect(task).toHaveBeenCalledTimes(1);
  });
});
