// @vitest-environment node
import { apply } from '@vikejs/elysia';
import { Elysia } from 'elysia';
import { describe, expect, it } from 'vitest';

import { taskNoStore } from '../middlewares/task-no-store';

function appWithPage() {
  const app = new Elysia();
  apply(app, [
    taskNoStore,
    () => new Response('<!doctype html><title>page</title>', { status: 404 }),
  ]);
  return app;
}

async function get(pathname: string) {
  return appWithPage().handle(new Request(`https://task.example.com${pathname}`));
}

describe('taskNoStore', () => {
  it.each([
    '/acme/projects/ENG/tasks/ENG-1',
    '/acme/projects/ENG/tasks/ENG-1/',
    '/acme/projects/ENG/tasks/00000000-0000-0000-0000-000000000000',
    '/acme/projects/ENG/tasks/ENG-1/index.pageContext.json',
    '/acme/projects/ENG/tasks/ENG-1/index.server.pageContext.json',
  ])('sets no-store on %s even on errors', async (pathname) => {
    const response = await get(pathname);
    expect(response.headers.get('cache-control')).toBe('no-store');
  });

  it.each(['/acme/projects/ENG', '/acme/projects/ENG/tasks', '/signin', '/'])(
    'leaves %s alone',
    async (pathname) => {
      const response = await get(pathname);
      expect(response.headers.get('cache-control')).toBeNull();
    },
  );
});
