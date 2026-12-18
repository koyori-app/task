// docs/src/scripts/mermaid-schedule.ts の試験。描く順と、世代が替わった後に描かない・入れない事を
// 描画の回数と順で縛る（時間には依らない。待ちは手で進める代役）。
import { test } from "node:test";
import assert from "node:assert/strict";
import { renderNearestFirst } from "../src/scripts/mermaid-schedule.ts";

function harness(distances, nearWithin = 800) {
	const log = [];
	let stale = false;
	const dist = new Map(distances.map((d, i) => [i, d]));
	const waits = [];
	const plan = {
		items: distances.map((_, i) => i),
		distance: (i) => dist.get(i),
		nearWithin,
		waitBeforeFar: (i) => {
			log.push(`wait:${i}`);
			return new Promise((resolve) => waits.push(resolve));
		},
		render: async (i) => {
			log.push(`render:${i}`);
			return () => log.push(`commit:${i}`);
		},
		isStale: () => stale,
		fail: (i, error) => log.push(`fail:${i}:${error.message}`),
	};
	const flush = () => new Promise((r) => setImmediate(r));
	return {
		log,
		plan,
		dist,
		markStale: () => (stale = true),
		/** 待ちを一つ進めて、次の待ちか終わりまで回す */
		async releaseWait() {
			waits.shift()();
			await flush();
		},
		flush,
	};
}

test("近い図を待たずに近い順に描き、遠い図は一つずつ待ってから描く", async () => {
	const h = harness([1200, 0, 500, 3000]);
	const done = renderNearestFirst(h.plan);
	await h.flush();
	assert.deepEqual(h.log, ["render:1", "commit:1", "render:2", "commit:2", "wait:0"]);
	await h.releaseWait();
	assert.deepEqual(h.log.slice(5), ["render:0", "commit:0", "wait:3"]);
	await h.releaseWait();
	await done;
	assert.deepEqual(h.log.slice(8), ["render:3", "commit:3"]);
});

test("待つ間にスクロールされたら、近くなった図を選び直す", async () => {
	const h = harness([1200, 3000]);
	const done = renderNearestFirst(h.plan);
	await h.flush();
	assert.deepEqual(h.log, ["wait:0"]);
	h.dist.set(1, 0);
	await h.releaseWait();
	assert.deepEqual(h.log.slice(1), ["render:1", "commit:1", "wait:0"]);
	await h.releaseWait();
	await done;
	assert.deepEqual(h.log.slice(4), ["render:0", "commit:0"]);
});

test("結果を入れる途中で投げた図はエラー表示に倒し、以降の図を描く", async () => {
	const h = harness([0, 100, 200]);
	h.plan.render = async (i) => {
		h.log.push(`render:${i}`);
		return () => {
			// wrapDiagram や fitSvgToContents が投げた時の代役
			if (i === 1) throw new Error("wrap failed");
			h.log.push(`commit:${i}`);
		};
	};
	await renderNearestFirst(h.plan);
	assert.deepEqual(h.log, [
		"render:0",
		"commit:0",
		"render:1",
		"fail:1:wrap failed",
		"render:2",
		"commit:2",
	]);
});

test("描く途中で世代が替わったら、描き終えた結果を入れず、残りも描かない", async () => {
	const h = harness([0, 100, 200]);
	h.plan.render = async (i) => {
		h.log.push(`render:${i}`);
		h.markStale();
		return () => h.log.push(`commit:${i}`);
	};
	await renderNearestFirst(h.plan);
	assert.deepEqual(h.log, ["render:0"]);
});

test("遠い図を待つ間に世代が替わったら描かない", async () => {
	const h = harness([0, 5000]);
	const done = renderNearestFirst(h.plan);
	await h.flush();
	assert.deepEqual(h.log, ["render:0", "commit:0", "wait:1"]);
	h.markStale();
	await h.releaseWait();
	await done;
	assert.deepEqual(h.log, ["render:0", "commit:0", "wait:1"]);
});
