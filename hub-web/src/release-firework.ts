import { PRESETS } from "./firework-pattern";
import type { FireworkShows } from "./firework-show";
import { isNewerRelease, stableReleaseVersion } from "./machine-version";

const STORAGE_PREFIX = "commander.release-firework";
const SETTLE_MS = 30_000;

export class ReleaseFirework {
  private memory = new Map<string, string>();

  constructor(private readonly shows: FireworkShows) {}

  observe(machineId: string, reportedVersion: string | undefined): void {
    const version = stableReleaseVersion(reportedVersion);
    if (!version) return;

    const record = () => {
      const machineKey = `${STORAGE_PREFIX}.machine.${machineId}`;
      const previous = stableReleaseVersion(this.read(machineKey));
      if (previous && !isNewerRelease(previous, version)) return;
      const introducedKey = `${STORAGE_PREFIX}.introduced`;
      const versionKey = `${STORAGE_PREFIX}.version.${version}`;
      const baseline = !previous && this.read(introducedKey);
      if (!baseline && !this.read(versionKey) && !this.play()) return;
      this.remember(machineKey, version);
      if (baseline) return;
      if (!previous) this.remember(introducedKey, "1");
      this.remember(versionKey, "1");
    };

    // Paired machines and open tabs share one receipt for each release.
    setTimeout(() => {
      const locks = navigator.locks;
      if (locks) void locks.request(STORAGE_PREFIX, record).catch(record);
      else record();
    }, SETTLE_MS);
  }

  private read(key: string): string | undefined {
    try { return localStorage.getItem(key) ?? this.memory.get(key); }
    catch { return this.memory.get(key); }
  }

  private remember(key: string, value: string): void {
    this.memory.set(key, value);
    try { localStorage.setItem(key, value); } catch { /* Storage can be unavailable. */ }
  }

  /** The release's own show, as the supervisor's shows are played: one preset of the same renderer. */
  play(): boolean {
    return this.shows.play(PRESETS.release!);
  }
}
