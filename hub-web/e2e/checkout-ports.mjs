import { createHash } from "node:crypto";
import { realpathSync } from "node:fs";
import { pathToFileURL } from "node:url";

const PORT_FLOOR = 20_000;
const LINUX_DEFAULT_EPHEMERAL_PORT_FLOOR = 32_768;

/**
 * The fixture and journey ports for the checkout at `dir` (the hub-web directory).
 * @param {string} dir
 * @returns {{ fixtures: number, journeys: number }}
 */
export function checkoutPorts(dir) {
  const digest = createHash("sha256").update(realpathSync(dir)).digest();
  const pairs = Math.floor((LINUX_DEFAULT_EPHEMERAL_PORT_FLOOR - PORT_FLOOR) / 2);
  const fixtures = PORT_FLOOR + (digest.readUInt32BE(0) % pairs) * 2;
  return { fixtures, journeys: fixtures + 1 };
}

const invokedDirectly =
  process.argv[1] !== undefined &&
  import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;
if (invokedDirectly) {
  const { fixtures, journeys } = checkoutPorts(process.argv[2] ?? ".");
  console.log(fixtures, journeys);
}
