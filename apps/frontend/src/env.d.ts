declare module '*.vue' {
  import type { DefineComponent } from 'vue';
  const component: DefineComponent<object, object, any>;
  export default component;
}

declare module '*.css';

interface ImportMetaEnv {
  /** 未設定なら SDK を読み込まない。vike build でバンドルへ埋め込まれる */
  readonly PUBLIC_ENV__SENTRY_DSN?: string;
  /** 0〜1。未設定なら 0.1。vike build でバンドルへ埋め込まれる */
  readonly PUBLIC_ENV__SENTRY_TRACES_SAMPLE_RATE?: string;
  /** 未設定ならビルドの mode（本番ビルドは production）。vike build でバンドルへ埋め込まれる */
  readonly PUBLIC_ENV__SENTRY_ENVIRONMENT?: string;
  /**
   * Office の文書のプレビュー（ibisOffice）を配る host の origin（例: `https://office-viewer.example.com`）。
   * 未設定なら、頁の host の前に `office-viewer.` を付けた物。vike build でバンドルへ埋め込まれる
   */
  readonly VITE_OFFICE_VIEWER_ORIGIN?: string;
}
