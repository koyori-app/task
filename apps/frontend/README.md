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
- Body font served from `/fonts/web/`: [Google Sans Flex](https://github.com/googlefonts/googlesans-flex) (Copyright 2015 The Google Sans Flex Authors), from the [`@fontsource-variable/google-sans-flex`](https://fontsource.org/fonts/google-sans-flex) package, licensed under the [SIL Open Font License 1.1](https://openfontlicense.org/open-font-license-official-text/). The license is served at `/fonts/web/licenses/google-sans-flex/LICENSE.txt`.
- Body font served from `/fonts/web/`: [Noto Sans JP](https://fonts.google.com/noto/specimen/Noto+Sans+JP) (Copyright 2014-2021 Adobe, with Reserved Font Name 'Source'), from the [`@fontsource-variable/noto-sans-jp`](https://fontsource.org/fonts/noto-sans-jp) package, licensed under the [SIL Open Font License 1.1](https://openfontlicense.org/open-font-license-official-text/). The license is served at `/fonts/web/licenses/noto-sans-jp/LICENSE.txt`.
- Body font served from `/fonts/web/`: [Noto Sans](https://github.com/notofonts/latin-greek-cyrillic) (Copyright 2022 The Noto Project Authors), from the [`@fontsource-variable/noto-sans`](https://fontsource.org/fonts/noto-sans) package, licensed under the [SIL Open Font License 1.1](https://openfontlicense.org/open-font-license-official-text/). The license is served at `/fonts/web/licenses/noto-sans/LICENSE.txt`.
