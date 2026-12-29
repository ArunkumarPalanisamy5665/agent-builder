export interface BenchmarkTask {
  id: string;
  title: string;
  prompt: string;
  validate: (output: string) => boolean;
}

export const BENCHMARK_TASKS: BenchmarkTask[] = [
  {
    id: "bugfix-off-by-one",
    title: "Fix off-by-one bug in binary search",
    prompt:
      "Fix this JavaScript function so it returns -1 when missing and finds edge elements. Output ONLY the corrected function body containing `high = arr.length - 1` and `while (low <= high)`:\n```js\nfunction binarySearch(arr, target) {\n  let low = 0, high = arr.length;\n  while (low < high) {\n    const mid = Math.floor((low + high) / 2);\n    if (arr[mid] === target) return mid;\n    if (arr[mid] < target) low = mid + 1;\n    else high = mid - 1;\n  }\n  return -1;\n}\n```",
    validate: (out) =>
      /high\s*=\s*arr\.length\s*-\s*1/.test(out) && /while\s*\(\s*low\s*<=\s*high\s*\)/.test(out),
  },
  {
    id: "typescript-type-guard",
    title: "Write TypeScript type guard",
    prompt:
      "Write a TypeScript type guard `isNonEmptyString(v: unknown): v is string` that returns true only for strings with trimmed length > 0. Output code only.",
    validate: (out) =>
      /is\s+string/.test(out) && /typeof\s+\w+\s*===\s*['"]string['"]/.test(out) && /trim\(\)/.test(out),
  },
  {
    id: "json-structured-extraction",
    title: "Return strict JSON refactor plan",
    prompt:
      'Return ONLY valid JSON (no markdown fences) matching {"risk":"low"|"medium"|"high","steps":["..."]} for renaming a helper function used in 2 files.',
    validate: (out) => {
      try {
        const cleaned = out.replace(/^```json\s*/i, "").replace(/```$/i, "").trim();
        const parsed = JSON.parse(cleaned) as { risk?: string; steps?: unknown };
        return (
          ["low", "medium", "high"].includes(String(parsed.risk)) &&
          Array.isArray(parsed.steps) &&
          parsed.steps.length > 0
        );
      } catch {
        return false;
      }
    },
  },
];
