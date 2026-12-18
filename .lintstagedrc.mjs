import path from 'node:path';

const FRONTEND = path.resolve('apps/frontend');

export default {
  // 整形のあと、変えたファイルに関係する単体テストだけを回す（全件は pre-push で回す）。
  // lint-staged はコマンドをシェルを通さずに分けるので、bash -c と引用符の入れ子は使わない
  // （入れ子にするとパスが届かず、--passWithNoTests で何も回らずに通る）
  // ストーリーの play 関数も、変えたファイルに関係するものを回す。CI でこれを回すのは VRT の撮影だけで、
  // そこで 1 件でも落ちると VRT のビルド全体が failed になる（部品の role を変えてストーリーが古い role を
  // 探し続けた例がある）。共通の decorator を通じてほぼ全部のストーリーが関係に入るので、30 秒ほどかかる
  "apps/frontend/**/*.{ts,tsx,vue,js,jsx,mjs,cjs}": (files) => {
    const relative = files.map((file) => path.relative(FRONTEND, file)).join(" ");
    return [
      "bash -c \"cd apps/frontend && pnpm fmt\"",
      `pnpm --dir apps/frontend exec vp test related --project unit --run --passWithNoTests ${relative}`,
      `pnpm --dir apps/frontend exec vp test related --project storybook --run --passWithNoTests ${relative}`,
    ];
  },
  "apps/backend/**/*.rs": () => [
    "bash -c \"cd apps/backend && cargo fmt --all\"",
    "bash -c \"cd apps/backend && cargo clippy --workspace --all-targets -- -D warnings\"",
  ],
};
