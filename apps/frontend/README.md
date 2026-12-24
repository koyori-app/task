Generated with [vike.dev/new](https://vike.dev/new) ([version 627](https://www.npmjs.com/package/create-vike/v/0.0.627)) using this command:

```sh
pnpm create vike@latest --vue --tailwindcss --hono --sentry --storybook
```

## Contents

- [Vike](#vike)
  - [Plus files](#plus-files)
  - [Routing](#routing)
  - [SSR](#ssr)
  - [HTML Streaming](#html-streaming)
- [Sentry Browser / Error Tracking & Performance Monitoring](#sentry-browser--error-tracking--performance-monitoring)
- [Bundled third-party assets](#bundled-third-party-assets)
- [Office の文書のプレビュー（ibisOffice）](#office-の文書のプレビューibisoffice)

## Vike

This app is ready to start. It's powered by [Vike](https://vike.dev) and [Vue](https://vuejs.org/guide/quick-start.html).

### Plus files

[The + files are the interface](https://vike.dev/config) between Vike and your code.

- [`+config.ts`](https://vike.dev/settings) — Settings (e.g. `<title>`)
- [`+Page.vue`](https://vike.dev/Page) — The `<Page>` component
- [`+data.ts`](https://vike.dev/data) — Fetching data (for your `<Page>` component)
- [`+Layout.vue`](https://vike.dev/Layout) — The `<Layout>` component (wraps your `<Page>` components)
- [`+Head.vue`](https://vike.dev/Head) - Sets `<head>` tags
- [`/pages/_error/+Page.vue`](https://vike.dev/error-page) — The error page (rendered when an error occurs)
- [`+onPageTransitionStart.ts`](https://vike.dev/onPageTransitionStart) and `+onPageTransitionEnd.ts` — For page transition animations

### Routing

[Vike's built-in router](https://vike.dev/routing) lets you choose between:

- [Filesystem Routing](https://vike.dev/filesystem-routing) (the URL of a page is determined based on where its `+Page.vue` file is located on the filesystem)
- [Route Strings](https://vike.dev/route-string)
- [Route Functions](https://vike.dev/route-function)

### SSR

SSR is enabled by default. You can [disable it](https://vike.dev/ssr) for all or specific pages.

### HTML Streaming

You can [enable/disable HTML streaming](https://vike.dev/stream) for all or specific pages.

## Sentry Browser / Error Tracking & Performance Monitoring

This app is integrated with [Sentry](https://sentry.io) for error tracking.

> \[!NOTE]
> Sentry Error Tracking is **only activated in production** (`import.meta.env.PROD === true`)!

**Testing Sentry** receiving Errors:

1. Build & Start the app `pnpm build && pnpm preview`.
2. open Testpage in browser: http://localhost:3000/sentry.
3. check your [Sentry Dashboard](https://sentry.io) for new Errors.

## Bundled third-party assets

- Emoji font in `public/fonts/twemoji/`: [Twemoji](https://github.com/jdecked/twemoji) graphics (Copyright Twitter, Inc. and other contributors, maintained by jdecked), licensed under [CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/), rebuilt into a COLRv0 font by `scripts/fonts/build-twemoji.sh`.

## Office の文書のプレビュー（ibisOffice）

タスクの添付の docx・xlsx・pptx・csv・tsv は、[ibisOffice](https://github.com/ibisjp/ibis-office)（`@ibisjp/ibis-office`、AGPL-3.0-only）で、読むだけで開く。PDF は pdf.js の viewer、txt と md は今の text のプレビューのまま。

- 部品: `src/components/tasks/OfficePreview.vue`（bytes を受け、ibisOffice の iframe に渡す）。設定と形式の判じは `src/lib/office-viewer.ts`。
- 配り: ibisOffice の editor は、task とは**別の host**（既定は `office-viewer.<task の host>`）から配る。task の cookie（Domain 無し）は別の host へ送られず、iframe の中の script は task の API・画面に届かない。振り分けと header は `server/office-viewer-headers.ts`、開発の配りと build の写しは `buildSrc/office-viewer.ts`。
- 画面の右下に「Powered by ibisOffice」と上流への link を出す（ibisOffice の NOTICE の AGPL-3.0 §7(b) の追加の条件）。build の写し（上流の `ibis-office-copy`）は `license.md` と `assets/artborders/ECMA-NOTICE.txt` を含み、そのまま配る。

### 手元で別の host を作る

`*.localhost` は Chromium・Firefox ともに手元（loopback）を指す。開発の server（`vike dev`）は `office-viewer.localhost` も受ける（`vite.config.ts` の `allowedHosts`）。

1. いつもどおり開発の server を起こす（例: `http://localhost:5174`）。
2. task の頁を `http://localhost:5174` で開く。添付の Office の文書を開くと、iframe は `http://office-viewer.localhost:5174/office-viewer/<版>/index.html` を読む。
3. 別の機から port を転送して見る時も、ブラウザの側で `localhost` と `office-viewer.localhost` の両方が転送の口に届けばよい（`*.localhost` は名前の解決を要らない）。

`127.0.0.1:5174` で頁を開くと、別の host は `office-viewer.127.0.0.1:5174` になり、解決できない。開発では `localhost` で開く。

### 本番の設定

| 変数                        | 側                         | 中身                                                                                                                      |
| --------------------------- | -------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| `VITE_OFFICE_VIEWER_ORIGIN` | build（bundle に埋め込む） | ibisOffice を配る origin（例: `https://office-viewer.example.com`）。無ければ頁の host の前に `office-viewer.` を付けた物 |
| `OFFICE_VIEWER_HOST`        | server                     | office の host（例: `office-viewer.example.com`）。無ければ名の頭が `office-viewer.` の host                              |
| `OFFICE_VIEWER_PARENT_HOST` | server                     | iframe を入れてよい task の host（CSP の `frame-ancestors`）。無ければ office の host から `office-viewer.` を外した物    |

office の host は、frontend の同じ server へ向ける（reverse proxy で host を足すだけ）。office の host では `/office-viewer/` の外は 404 になり、SSR も API の proxy も通らない。名に「ibisOffice」を含めない（上流の docs/TRADEMARK.md は、名を含む domain に許しを求める）。

### 字体を自前で配る

ibisOffice は、既定では字体と効果音の一覧を GitHub から取りに行く。task では一覧を自前の物に向け、外へは取りに行かせない（`officeViewerOptions` の `resources`）。字体を置かなければ空の一覧を配り、ibisOffice は手元の字体で描く。

字体を置くなら、上流の script（Node の標準の library だけで動く）で、配る版の一覧から取る。置き場は git の外（`.office-viewer-resources/`）で、build がそのまま写す。

```sh
cd apps/frontend
curl -fsSLo /tmp/fetch-web-resources.mjs \
  https://raw.githubusercontent.com/ibisjp/ibis-office/v0.8.13/scripts/fetch-web-resources.mjs
node /tmp/fetch-web-resources.mjs --out .office-viewer-resources --fonts \
  --font-list https://raw.githubusercontent.com/ibisjp/ibis-office/v0.8.13/docs/font-list.txt \
  --ids BIZUDGothic,BIZUDMincho
```

取る字体は SIL OFL 1.1 の物（BIZ UDゴシック・BIZ UD明朝）。各 dir の `LICENSE` も一緒に置かれ、そのまま配る。

### 版の上げ

`pnpm-workspace.yaml` の catalog の `@ibisjp/ibis-office` と、`src/lib/office-viewer.ts` の `OFFICE_VIEWER_VERSION` を揃えて上げる（`src/lib/__tests__/office-viewer.test.ts` が食い違いを落とす）。1.0 より前は minor で口が変わりうるので、上げたら Office の文書のプレビューを実際に開いて確かめる。
