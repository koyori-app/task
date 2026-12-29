import { afterEach, describe, expect, it, vi } from 'vitest';

// vite.config.ts は別の tsconfig（tsconfig.node.json）の持ち物なので、型を通さず実行時のパスで読む
const viteConfigPath = '../../vite.config';

const loadBuildConfig = async (nodeEnv: string) => {
  vi.resetModules();
  vi.stubEnv('NODE_ENV', nodeEnv);
  const { default: config } = await import(/* @vite-ignore */ viteConfigPath);
  return (await config({ command: 'build', mode: nodeEnv })).build;
};

describe('vite.config の build.sourcemap', () => {
  afterEach(() => vi.unstubAllEnvs());

  it('本番では未設定にして、sentryVitePlugin に任せる', async () => {
    expect(await loadBuildConfig('production')).toHaveProperty('sourcemap', undefined);
  });

  it('本番以外では作る', async () => {
    expect(await loadBuildConfig('development')).toHaveProperty('sourcemap', true);
  });
});
