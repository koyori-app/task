/**
 * 埋め込める URL を読み、iframe の src を組む。src は URL から取り出した ID だけで組み、
 * 書き手の URL をそのまま iframe に渡さない（Figma だけは公式の形どおり URL を引数で渡す）。
 * client（要素とエディタ）と remark 層の両方から使うので、依存を持たない。
 */
export type EmbedProvider =
  | 'youtube'
  | 'vimeo'
  | 'x'
  | 'figma'
  | 'googleMaps'
  | 'spotify'
  | 'codepen';

export type Embed = {
  provider: EmbedProvider;
  /** 画面に出すサービス名 */
  label: string;
  src: string;
  /** 幅に対する比（16 / 9 など）。無ければ `height` の固定の高さ */
  aspectRatio?: number;
  height?: number;
  /** 埋め込みの中から高さが届く（X） */
  resizable?: boolean;
};

const YOUTUBE_ID = /^[\w-]{11}$/;

/** YouTube の `t=90` / `t=1m30s` / `start=90` を秒にする */
function youtubeStart(url: URL): number | null {
  const raw = url.searchParams.get('t') ?? url.searchParams.get('start');
  if (!raw) return null;
  const match = /^(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s?)?$/.exec(raw);
  if (!match) return null;
  const [, h = '0', m = '0', s = '0'] = match;
  const seconds = Number(h) * 3600 + Number(m) * 60 + Number(s);
  return seconds > 0 ? seconds : null;
}

function youtube(url: URL, host: string, segments: string[]): Embed | null {
  let id: string | undefined;
  if (host === 'youtu.be') id = segments[0];
  else if (['youtube.com', 'm.youtube.com', 'music.youtube.com'].includes(host)) {
    if (segments[0] === 'watch' && segments.length === 1) id = url.searchParams.get('v') ?? '';
    else if (['shorts', 'embed', 'live'].includes(segments[0] ?? '')) id = segments[1];
  }
  if (!id || !YOUTUBE_ID.test(id)) return null;
  const start = youtubeStart(url);
  return {
    provider: 'youtube',
    label: 'YouTube',
    src: `https://www.youtube-nocookie.com/embed/${id}${start ? `?start=${start}` : ''}`,
    aspectRatio: 16 / 9,
  };
}

function vimeo(host: string, segments: string[]): Embed | null {
  if (host !== 'vimeo.com') return null;
  const [id, hash] = segments;
  if (!id || !/^\d+$/.test(id) || segments.length > 2) return null;
  if (hash !== undefined && !/^[0-9a-f]+$/.test(hash)) return null;
  return {
    provider: 'vimeo',
    label: 'Vimeo',
    src: `https://player.vimeo.com/video/${id}${hash ? `?h=${hash}` : ''}`,
    aspectRatio: 16 / 9,
  };
}

function x(host: string, segments: string[]): Embed | null {
  if (!['x.com', 'twitter.com', 'mobile.twitter.com', 'mobile.x.com'].includes(host)) return null;
  const [user, status, id] = segments;
  if (!user || status !== 'status' || !id || !/^\d+$/.test(id)) return null;
  return {
    provider: 'x',
    label: 'X',
    src: `https://platform.twitter.com/embed/Tweet.html?id=${id}&dnt=true`,
    height: 400,
    resizable: true,
  };
}

function figma(url: URL, host: string, segments: string[]): Embed | null {
  if (host !== 'figma.com') return null;
  if (!['file', 'design', 'proto', 'board', 'slides'].includes(segments[0] ?? '') || !segments[1])
    return null;
  return {
    provider: 'figma',
    label: 'Figma',
    src: `https://www.figma.com/embed?embed_host=koyori&url=${encodeURIComponent(url.href)}`,
    aspectRatio: 16 / 9,
  };
}

/** `@35.68,139.76,15z` の緯度・経度・倍率 */
const MAPS_AT = /^@(-?\d+(?:\.\d+)?),(-?\d+(?:\.\d+)?)(?:,(\d+(?:\.\d+)?)z)?/;

function googleMaps(url: URL, host: string, segments: string[]): Embed | null {
  const google = host === 'maps.google.com' || /^google\.[a-z]{2,3}(?:\.[a-z]{2})?$/.test(host);
  if (!google) return null;
  const rest = host === 'maps.google.com' ? segments : segments.slice(1);
  if (host !== 'maps.google.com' && segments[0] !== 'maps') return null;
  let query = url.searchParams.get('q') ?? url.searchParams.get('query');
  let zoom: string | undefined;
  if (rest[0] === 'place' && rest[1]) query ??= rest[1].replace(/\+/g, ' ');
  const at = rest.map((segment) => MAPS_AT.exec(segment)).find(Boolean);
  if (at) {
    query ??= `${at[1]},${at[2]}`;
    zoom = at[3] ? String(Math.round(Number(at[3]))) : undefined;
  }
  if (!query) return null;
  return {
    provider: 'googleMaps',
    label: 'Google マップ',
    src: `https://maps.google.com/maps?q=${encodeURIComponent(query)}${zoom ? `&z=${zoom}` : ''}&output=embed`,
    height: 400,
  };
}

const SPOTIFY_TYPES = new Set(['track', 'album', 'playlist', 'episode', 'show', 'artist']);

function spotify(host: string, segments: string[]): Embed | null {
  if (host !== 'open.spotify.com') return null;
  const parts = /^intl-[a-z-]+$/i.test(segments[0] ?? '') ? segments.slice(1) : segments;
  const [type, id] = parts;
  if (!type || !SPOTIFY_TYPES.has(type) || !id || !/^[A-Za-z0-9]{22}$/.test(id)) return null;
  return {
    provider: 'spotify',
    label: 'Spotify',
    src: `https://open.spotify.com/embed/${type}/${id}`,
    height: type === 'track' || type === 'episode' ? 152 : 352,
  };
}

function codepen(host: string, segments: string[]): Embed | null {
  if (host !== 'codepen.io') return null;
  const [user, kind, id] = segments;
  if (!user || !/^[\w-]+$/.test(user) || !['pen', 'full', 'details'].includes(kind ?? ''))
    return null;
  if (!id || !/^\w+$/.test(id)) return null;
  return {
    provider: 'codepen',
    label: 'CodePen',
    src: `https://codepen.io/${user}/embed/${id}?default-tab=result`,
    height: 400,
  };
}

/** 埋め込める URL なら埋め込みの中身を、そうでなければ null を返す */
export function parseEmbed(href: string): Embed | null {
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return null;
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return null;
  if (url.username || url.password || url.port) return null;
  const host = url.hostname.toLowerCase().replace(/^www\./, '');
  const segments = url.pathname.split('/').filter(Boolean).map(decodeSegment);
  if (segments.some((segment) => segment === null)) return null;
  const parts = segments as string[];
  return (
    youtube(url, host, parts) ??
    vimeo(host, parts) ??
    x(host, parts) ??
    figma(url, host, parts) ??
    googleMaps(url, host, parts) ??
    spotify(host, parts) ??
    codepen(host, parts)
  );
}

function decodeSegment(segment: string): string | null {
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
}
