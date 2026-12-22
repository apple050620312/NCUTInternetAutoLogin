const DAY = 24 * 60 * 60 * 1000;
const RETRY = 5 * 60 * 1000;

/** Check now, then daily. Retry sooner after a failure, such as starting before the campus login. */
export async function watchForUpdates(check: () => Promise<void>): Promise<void> {
  let delay = DAY;
  try { await check(); } catch { delay = RETRY; }
  setTimeout(() => void watchForUpdates(check), delay);
}

/** Compare release versions such as 4.10.0 and 4.9.1. Anything else is not an update. */
export function isNewer(latest: string, current: string): boolean {
  const parse = (version: string) => /^\d+\.\d+\.\d+$/.test(version) ? version.split('.').map(Number) : undefined;
  const next = parse(latest);
  const installed = parse(current);
  if (!next || !installed) return false;
  const index = next.findIndex((part, i) => part !== installed[i]);
  return index >= 0 && next[index] > installed[index];
}
