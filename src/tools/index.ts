import { deviceTools } from "./deviceTools.js";
import { fsTools } from "./fsTools.js";
import { gitTools } from "./gitTools.js";
import { ToolRegistry } from "./registry.js";
import { shellTools } from "./shellTools.js";

export function createDefaultToolRegistry(): ToolRegistry {
  const registry = new ToolRegistry();
  for (const t of [...fsTools, ...shellTools, ...gitTools, ...deviceTools]) {
    registry.register(t);
  }
  return registry;
}
