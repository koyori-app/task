/**
 * 本文を UTF-8 として読み、UTF-16 単位の長さが `limit` を超えた時点で読むのをやめてストリームを解放する。
 * 超えたら null、超えなければ本文全体を返す（本文の無い応答は空文字）。
 *
 * 復号は Response.text() と同じ（先頭の BOM を外し、不正な列は U+FFFD）。超えたかどうかの判定も
 * text() の後で長さを見るのと同じになる: 逐次の復号は多バイト文字の途中を次の塊まで持ち越すので、
 * 途中までの長さは最後まで読んだ長さを超えない（サロゲートペアの 2 単位も一度に出る）。
 * 読み取りの失敗は text() と同じく投げる。
 */
export async function readTextWithin(response: Response, limit: number): Promise<string | null> {
  if (!response.body) return '';
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let text = '';
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    text += decoder.decode(value, { stream: true });
    if (text.length > limit) {
      await reader.cancel().catch(() => {});
      return null;
    }
  }
  text += decoder.decode();
  return text.length > limit ? null : text;
}
