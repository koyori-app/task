import { describe, expect, it, vi } from 'vitest';
import { collectPages } from '../cursor-pages';

function response(cursor?: string) {
  const headers = new Headers();
  if (cursor) headers.set('X-Next-Cursor', cursor);
  return new Response(null, { headers });
}

describe('collectPages', () => {
  it('collects pages in order and passes the cursor', async () => {
    const fetchPage = vi
      .fn()
      .mockResolvedValueOnce({ data: ['a'], response: response('c2') })
      .mockResolvedValueOnce({ data: ['b'], response: response() });
    const pages = await collectPages(fetchPage, new AbortController().signal);
    expect(pages).toEqual([['a'], ['b']]);
    expect(fetchPage).toHaveBeenNthCalledWith(1, undefined);
    expect(fetchPage).toHaveBeenNthCalledWith(2, 'c2');
  });

  it('rejects a repeated cursor', async () => {
    const fetchPage = vi.fn().mockResolvedValue({ data: [], response: response('same') });
    await expect(collectPages(fetchPage, new AbortController().signal)).rejects.toThrow(
      'cursor repeated',
    );
  });

  it('rejects when a later page fails', async () => {
    const fetchPage = vi
      .fn()
      .mockResolvedValueOnce({ data: [1], response: response('next') })
      .mockRejectedValueOnce(new Error('boom'));
    await expect(collectPages(fetchPage, new AbortController().signal)).rejects.toThrow('boom');
  });

  it('stops on abort before fetching again', async () => {
    const controller = new AbortController();
    const fetchPage = vi.fn().mockImplementation(async () => {
      controller.abort();
      return { data: [], response: response('next') };
    });
    await expect(collectPages(fetchPage, controller.signal)).rejects.toBeTruthy();
    expect(fetchPage).toHaveBeenCalledTimes(1);
  });
});
