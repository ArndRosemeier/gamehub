// Introducer smoke test: a host registers, a player joins, each learns the other's address.
import { createSocket } from "node:dgram";
import { start } from "../src/introducer.ts";

const port = 18491;
const intro = start(port);
const sock = () => new Promise((ok) => { const s = createSocket("udp4"); s.bind(0, "127.0.0.1", () => ok(s)); });
const next = (s) => new Promise((ok) => s.once("message", (m) => ok({ kind: m[2], text: m.subarray(3).toString() })));
const pkt = (k, t) => Buffer.concat([Buffer.from("Si"), Buffer.from([k]), Buffer.from(t)]);
const host = await sock(), player = await sock();
const fail = (why) => { console.error("introducer:", why); process.exit(1); };

host.send(pkt(1, "game-1"), port, "127.0.0.1");
const seen = await next(host);
if (seen.kind !== 2 || !seen.text.endsWith(`:${host.address().port}`)) fail(`SEEN ${JSON.stringify(seen)}`);
const toHost = next(host), toPlayer = next(player);
player.send(pkt(3, "game-1"), port, "127.0.0.1");
const [a, b] = await Promise.all([toHost, toPlayer]);
if (a.kind !== 4 || !a.text.endsWith(`:${player.address().port}`)) fail(`PEER to host ${JSON.stringify(a)}`);
if (b.kind !== 4 || !b.text.endsWith(`:${host.address().port}`)) fail(`PEER to player ${JSON.stringify(b)}`);
player.send(pkt(3, "nope"), port, "127.0.0.1");
const u = await next(player);
if (u.kind !== 5) fail(`UNKNOWN ${JSON.stringify(u)}`);
console.log("introducer: ok");
host.close(); player.close(); intro.close();
