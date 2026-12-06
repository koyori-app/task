/**
 * commit SHA の形: 40 桁（SHA-1）か 64 桁（SHA-256）の小文字 16 進。
 *
 * 正本は backend の `common::validation::COMMIT_SHA_PATTERN` で、openapi の
 * `CreateReviewRequest.head_sha` の `pattern` に同じ字で出る。ここはその写しで、
 * 字が一致することを `__tests__/commit-sha.test.ts` が openapi.json と突き合わせて縛る。
 *
 * どちらの形かは repo の性質で決まる（GitHub は SHA-1 だけ、Forgejo と GitLab は
 * SHA-256 の repo も持ちうる）ので、forge を見分けずに両方を受ける。
 */
export const COMMIT_SHA = /^([0-9a-f]{40}|[0-9a-f]{64})$/;
