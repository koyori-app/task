/**
 * Mermaid 図を描く順と、要らなくなった描画を省く仕組み（DOM に依らない部分）。
 *
 * 画面に近い図から一つずつ描き、遠い図は前に待つ（idle か、図が近づくまで）。
 * 待った後は選び直す（待つ間にスクロールされうる）。待った後は、遠いままでも描く
 * （全図を描き切るのは今までと同じ。スクロールで現れた時に描きかけで見せない）。
 * テーマ切替やページ遷移で世代が替わったら、残りを描かず、描き終えた結果も入れない。
 */
export interface RenderPlan<T> {
	items: readonly T[];
	/** 画面からの距離（px）。0 は画面の中 */
	distance(item: T): number;
	/** この距離以内の図は待たずに描く */
	nearWithin: number;
	/** 遠い図を描く前に待つ（idle か、図が近づくまで） */
	waitBeforeFar(item: T): Promise<void>;
	/** 描く。描いた結果を入れる関数を返す（世代が替わっていたら呼ばない） */
	render(item: T): Promise<() => void>;
	/** 結果を入れる途中で投げた時に、その図をエラー表示にする（残りの図は続けて描く） */
	fail(item: T, error: unknown): void;
	/** 世代が替わったか */
	isStale(): boolean;
}

export async function renderNearestFirst<T>(plan: RenderPlan<T>): Promise<void> {
	const rest = [...plan.items];
	let waited = false;
	while (rest.length > 0) {
		if (plan.isStale()) return;
		let best = 0;
		for (let i = 1; i < rest.length; i++) {
			if (plan.distance(rest[i]) < plan.distance(rest[best])) best = i;
		}
		const item = rest[best];
		if (!waited && plan.distance(item) > plan.nearWithin) {
			await plan.waitBeforeFar(item);
			waited = true;
			continue;
		}
		waited = false;
		rest.splice(best, 1);
		const commit = await plan.render(item);
		if (plan.isStale()) return;
		try {
			commit();
		} catch (e) {
			plan.fail(item, e);
		}
	}
}
