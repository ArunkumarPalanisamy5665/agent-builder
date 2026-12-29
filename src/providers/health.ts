export interface CooldownEntry {
  untilMs: number;
  reason: string;
  failures: number;
}

export class ProviderHealthTracker {
  private readonly cooldowns = new Map<string, CooldownEntry>();

  private key(providerId: string, model: string): string {
    return `${providerId}::${model}`;
  }

  isCoolingDown(providerId: string, model: string, now = Date.now()): boolean {
    const entry = this.cooldowns.get(this.key(providerId, model));
    if (!entry) return false;
    if (entry.untilMs <= now) {
      this.cooldowns.delete(this.key(providerId, model));
      return false;
    }
    return true;
  }

  recordFailure(
    providerId: string,
    model: string,
    reason: string,
    cooldownMs: number,
    now = Date.now()
  ): void {
    const k = this.key(providerId, model);
    const prev = this.cooldowns.get(k);
    const failures = (prev?.failures ?? 0) + 1;
    // Cap exponential backoff at 6 hours.
    const effectiveCooldown = Math.min(cooldownMs * Math.pow(1.5, Math.min(failures - 1, 5)), 6 * 3600_000);
    this.cooldowns.set(k, {
      untilMs: now + effectiveCooldown,
      reason,
      failures,
    });
  }

  recordSuccess(providerId: string, model: string): void {
    this.cooldowns.delete(this.key(providerId, model));
  }

  getCooldownsForProvider(
    providerId: string,
    now = Date.now()
  ): Array<{ model: string; until: string; reason: string }> {
    const result: Array<{ model: string; until: string; reason: string }> = [];
    for (const [k, entry] of this.cooldowns.entries()) {
      if (!k.startsWith(`${providerId}::`)) continue;
      if (entry.untilMs <= now) {
        this.cooldowns.delete(k);
        continue;
      }
      result.push({
        model: k.slice(providerId.length + 2),
        until: new Date(entry.untilMs).toISOString(),
        reason: entry.reason,
      });
    }
    return result;
  }
}
