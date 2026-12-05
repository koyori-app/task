/**
 * kfm-embed のタグ名（単一ソース）。emit（remark プラグイン）・sanitize・client 登録の三点が
 * 同じタグを参照する（_client-registry.ts の「三点を揃えること」）。どちらの層にも依存しない。
 */
export const KFM_EMBED_TAG = 'kfm-embed' as const;
