// GameHub introducer: tells two players each other's address, so their games
// can reach one another directly through home routers ("hole punching").
// No game traffic passes here, and no game code runs here: one small packet
// in, at most two small packets out.
//
// UDP on INTRODUCER_PORT (default 8491). Every packet is "Si", a kind byte and UTF-8 text:
//   1 REGISTER <game>   a game server, every ~10 s from its game socket: "I host <game>"
//   2 SEEN <addr>       reply to REGISTER: the address the introducer sees (what players will use)
//   3 JOIN <game>       a player's game, from the socket it will play on: "introduce me to <game>"
//   4 PEER <addr>       to the player: the host's address; to the host: the player's address
//   5 UNKNOWN <game>    reply to JOIN: no such game registered (or it lapsed)
// A registration lapses 30 s after its last REGISTER. Exposure: this port must be reachable
// from the internet (it cannot go through the Cloudflare tunnel, which carries no UDP).
import { createSocket } from "node:dgram";
import type { RemoteInfo } from "node:dgram";
import { networkInterfaces } from "node:os";

const PORT = Number(process.env.INTRODUCER_PORT ?? 8491);
const LAPSE_MS = 30_000;
const MAX_GAMES = 10_000;
const MAX_ID = 64;
/// Packets one address may send per second before it is ignored for that second.
const RATE = 20;

const REGISTER = 1, SEEN = 2, JOIN = 3, PEER = 4, UNKNOWN = 5;

type Host = { addr: string; port: number; family: string; seen: number };
const games = new Map<string, Host>();
const budget = new Map<string, number>();

function text(addr: string, port: number, family: string): string {
  return family === "IPv6" ? `[${addr}]:${port}` : `${addr}:${port}`;
}

function packet(kind: number, body: string): Buffer {
  return Buffer.concat([Buffer.from("Si"), Buffer.from([kind]), Buffer.from(body, "utf8")]);
}

/// Reads a packet: its kind and a valid game id, or null.
export function read(msg: Buffer): { kind: number; id: string } | null {
  if (msg.length < 4 || msg.length > 3 + MAX_ID || msg[0] !== 0x53 || msg[1] !== 0x69) return null;
  const id = msg.subarray(3).toString("utf8");
  if (!/^[A-Za-z0-9_-]+$/.test(id)) return null;
  return { kind: msg[2], id };
}

/// Whether this machine speaks IPv6 at all (then one socket takes both families).
function hasIpv6(): boolean {
  return Object.values(networkInterfaces()).some((list) => (list ?? []).some((i) => i.family === "IPv6"));
}

export function start(port = PORT, family: "udp4" | "udp6" = hasIpv6() ? "udp6" : "udp4") {
  const socket = family === "udp6" ? createSocket({ type: "udp6", ipv6Only: false }) : createSocket("udp4");
  const send = (b: Buffer, to: { address: string; port: number }) =>
    socket.send(b, to.port, to.address, () => {});

  socket.on("message", (msg: Buffer, from: RemoteInfo) => {
    const who = `${from.address}`;
    const used = (budget.get(who) ?? 0) + 1;
    budget.set(who, used);
    if (used > RATE) return;
    const p = read(msg);
    if (!p) return;
    const now = Date.now();
    if (p.kind === REGISTER) {
      if (!games.has(p.id) && games.size >= MAX_GAMES) return;
      games.set(p.id, { addr: from.address, port: from.port, family: from.family, seen: now });
      send(packet(SEEN, text(from.address, from.port, from.family)), from);
    } else if (p.kind === JOIN) {
      const host = games.get(p.id);
      if (!host || now - host.seen > LAPSE_MS) {
        games.delete(p.id);
        send(packet(UNKNOWN, p.id), from);
        return;
      }
      send(packet(PEER, text(host.addr, host.port, host.family)), from);
      send(packet(PEER, text(from.address, from.port, from.family)), { address: host.addr, port: host.port });
    }
  });

  const tidy = setInterval(() => {
    budget.clear();
    const now = Date.now();
    for (const [id, h] of games) if (now - h.seen > LAPSE_MS) games.delete(id);
  }, 1000);
  tidy.unref();

  socket.bind(port, () => console.log(`introducer: udp ${port}`));
  return socket;
}

if (import.meta.url === `file://${process.argv[1]}`) start();
