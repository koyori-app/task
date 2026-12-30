// backend の service::task_search::normalize_query と同じ上限
const MAX_QUERY_CHARS = 255;
const MAX_QUERY_TERMS = 30;
const MAX_MENTION_TERMS = 10;

// Rust の `str::trim` と `split_whitespace` が空白とみなす Unicode の White_Space。
// JavaScript の `trim` と `\s` は U+FEFF を含み U+0085 を含まないので、語数の判定が API とずれる
const EDGE_WHITE_SPACE = /^\p{White_Space}+|\p{White_Space}+$/gu;
const WHITE_SPACE_RUN = /\p{White_Space}+/u;

/** 検索語の前後の空白を backend（Rust の `str::trim`）と同じ集合で落とす */
export function trimTaskSearchQuery(query: string): string {
  return query.replace(EDGE_WHITE_SPACE, '');
}

/** `/tasks/search` が 400 を返す長さの検索語（`trimTaskSearchQuery` 済み）なら、その理由。送れるなら null */
export function taskSearchLimitError(query: string): string | null {
  // backend はコードポイント単位で数えるので、String.length ではなく Array.from で数える
  if (Array.from(query).length > MAX_QUERY_CHARS) {
    return `検索語は ${MAX_QUERY_CHARS} 文字以内で入力してください`;
  }
  const words = query.split(WHITE_SPACE_RUN);
  if (words.length > MAX_QUERY_TERMS) {
    return `検索語は ${MAX_QUERY_TERMS} 語以内で入力してください`;
  }
  if (words.filter((word) => /^@./u.test(word)).length > MAX_MENTION_TERMS) {
    return `検索語の @名 は ${MAX_MENTION_TERMS} 語以内で入力してください`;
  }
  return null;
}
