import type { ModelRouter } from "../providers/router.js";

export interface PlanStep {
  id: number;
  title: string;
  description: string;
  status: "pending" | "done";
}

export async function createTaskPlan(
  router: ModelRouter,
  task: string,
  repoSummary: string
): Promise<{ steps: PlanStep[]; providerId: string; model: string }> {
  const res = await router.chat("REASONING", {
    messages: [
      {
        role: "system",
        content:
          'You are a senior software architect. Break the user coding task into 3-7 concrete, minimal steps. Return strict JSON: {"steps":[{"id":1,"title":"...","description":"..."}]}',
      },
      {
        role: "user",
        content: `Task:\n${task}\n\nRepository summary:\n${repoSummary.slice(0, 8000)}`,
      },
    ],
    jsonMode: true,
    temperature: 0.1,
  });

  try {
    const clean = res.content.replace(/^```json\s*/i, "").replace(/```$/i, "").trim();
    const parsed = JSON.parse(clean) as {
      steps?: Array<{ id?: number; title?: string; description?: string }>;
    };
    const steps: PlanStep[] = (parsed.steps ?? []).map((s, idx) => ({
      id: s.id ?? idx + 1,
      title: String(s.title ?? `Step ${idx + 1}`),
      description: String(s.description ?? ""),
      status: "pending",
    }));
    if (steps.length > 0) {
      return { steps, providerId: res.providerId, model: res.model };
    }
  } catch {
    // fallback if a free model ignores JSON mode
  }

  return {
    steps: [
      {
        id: 1,
        title: "Analyze task and repository",
        description: task,
        status: "pending",
      },
    ],
    providerId: res.providerId,
    model: res.model,
  };
}
