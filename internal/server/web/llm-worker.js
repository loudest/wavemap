// WaveMap isolated WebGPU Browser 3B LLM Worker.
// Loaded only when the user explicitly selects Browser 3B Wall Inference in Settings.

const ALLOWED_MODELS = new Set([
  "Qwen2.5-3B-Instruct-q4f16_1-MLC",
  "Llama-3.2-3B-Instruct-q4f16_1-MLC",
  "Qwen2.5-1.5B-Instruct-q4f16_1-MLC",
]);

const WEBLLM_MODULE_URL = "https://cdn.jsdelivr.net/npm/@mlc-ai/web-llm@0.2.89/+esm";
const MAX_PROMPT_CHARS = 32 * 1024;
const MAX_OUTPUT_CHARS = 128 * 1024;

let webllmMod = null;
let engine = null;
let loadedKey = "";
let refining = false;

function stripThinkBlocks(text) {
  return String(text || "").replace(/<think>[\s\S]*?(?:<\/think>|$)/gi, "");
}

function parseStrictFinite(val) {
  if (typeof val === "number") {
    return Number.isFinite(val) ? val : NaN;
  }
  if (typeof val === "string") {
    const t = val.trim();
    if (!t) return NaN;
    const n = Number(t);
    return Number.isFinite(n) ? n : NaN;
  }
  return NaN;
}

function extractCodeFence(text) {
  const start = text.indexOf("```");
  if (start < 0) return "";
  let after = text.slice(start + 3);
  const nl = after.indexOf("\n");
  if (nl >= 0) after = after.slice(nl + 1);
  const end = after.indexOf("```");
  if (end < 0) return "";
  return after.slice(0, end).trim();
}

function parseWallsFromLLMText(raw) {
  const bounded = String(raw || "").slice(0, MAX_OUTPUT_CHARS);
  const cleaned = stripThinkBlocks(bounded);
  const candidate = extractCodeFence(cleaned) || cleaned.trim();
  const tries = [candidate];
  const objA = candidate.indexOf("{");
  const objB = candidate.lastIndexOf("}");
  if (objA >= 0 && objB > objA) {
    tries.push(candidate.slice(objA, objB + 1));
  }
  const arrA = candidate.indexOf("[");
  const arrB = candidate.lastIndexOf("]");
  if (arrA >= 0 && arrB > arrA) {
    tries.push(candidate.slice(arrA, arrB + 1));
  }
  for (const chunk of tries) {
    try {
      const parsed = JSON.parse(chunk);
      const arr = Array.isArray(parsed)
        ? parsed
        : parsed && Array.isArray(parsed.walls)
          ? parsed.walls
          : null;
      if (!arr) continue;
      return arr
        .slice(0, 64)
        .map((w) => {
          if (!w || typeof w !== "object") return null;
          const x1 = parseStrictFinite(w.x1);
          const y1 = parseStrictFinite(w.y1);
          const x2 = parseStrictFinite(w.x2);
          const y2 = parseStrictFinite(w.y2);
          if (!Number.isFinite(x1) || !Number.isFinite(y1) || !Number.isFinite(x2) || !Number.isFinite(y2)) {
            return null;
          }
          const conf = parseStrictFinite(w.confidence);
          return {
            x1,
            y1,
            x2,
            y2,
            kind: typeof w.kind === "string" ? w.kind.slice(0, 32) : "partition",
            material: typeof w.material === "string" ? w.material.slice(0, 32) : "drywall",
            confidence: Number.isFinite(conf) ? conf : 0.78,
          };
        })
        .filter(Boolean);
    } catch (_) {
      // Try next candidate slice.
    }
  }
  throw new Error("Browser LLM output did not contain a valid JSON walls array.");
}

async function checkWebGPU() {
  if (typeof navigator === "undefined" || !navigator.gpu) {
    return {
      available: false,
      detail: "WebGPU unavailable in this browser (use Chrome/Edge/Brave with WebGPU or Local Server mode).",
    };
  }
  try {
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) {
      return {
        available: false,
        detail: "No WebGPU adapter found (GPU may be disabled or unsupported on this driver).",
      };
    }
    if (adapter.features && !adapter.features.has("shader-f16")) {
      return {
        available: false,
        detail: "WebGPU adapter lacks shader-f16 support required by q4f16_1 3B models (use Local Server mode instead).",
      };
    }
    const info = adapter.info || {};
    const label = [info.vendor, info.architecture, info.device].filter(Boolean).join(" ").trim();
    return {
      available: true,
      detail: label ? `WebGPU ready (${label})` : "WebGPU adapter ready",
    };
  } catch (err) {
    return {
      available: false,
      detail: `WebGPU probe failed: ${err && err.message ? err.message : String(err)}`,
    };
  }
}

async function ensureEngine(modelId) {
  if (!ALLOWED_MODELS.has(modelId)) {
    throw new Error("Unsupported Browser 3B model ID.");
  }
  const gpu = await checkWebGPU();
  if (!gpu.available) {
    throw new Error(gpu.detail);
  }
  if (engine && loadedKey === modelId) {
    return engine;
  }
  if (engine) {
    try {
      await engine.unload();
    } catch (_) {
      // Ignore unload cleanup errors.
    }
    engine = null;
    loadedKey = "";
  }

  const progressCb = (report) => {
    self.postMessage({
      type: "progress",
      progress: typeof report?.progress === "number" ? report.progress : 0,
      text: String(report?.text || "Loading 3B model..."),
    });
  };

  self.postMessage({
    type: "progress",
    progress: 0.05,
    text: "Loading WebLLM runtime...",
  });
  try {
    webllmMod = await import(WEBLLM_MODULE_URL);
  } catch (err) {
    throw new Error(
      `Failed to load WebLLM runtime (check network/CSP): ${err && err.message ? err.message : String(err)}`
    );
  }
  if (!webllmMod || typeof webllmMod.CreateMLCEngine !== "function") {
    throw new Error("Loaded WebLLM module does not export CreateMLCEngine.");
  }

  engine = await webllmMod.CreateMLCEngine(modelId, {
    initProgressCallback: progressCb,
  });
  loadedKey = modelId;
  return engine;
}

self.addEventListener("message", async (ev) => {
  const msg = ev.data || {};
  if (msg.type === "check_gpu") {
    const res = await checkWebGPU();
    self.postMessage({ type: "gpu_status", ...res });
    return;
  }

  if (msg.type === "unload") {
    if (engine) {
      try {
        await engine.unload();
      } catch (_) {
        // Ignore cleanup errors.
      }
    }
    engine = null;
    loadedKey = "";
    self.postMessage({ type: "unloaded" });
    return;
  }

  if (msg.type === "refine") {
    if (refining) {
      self.postMessage({
        type: "error",
        error: "Browser LLM refinement already in progress.",
      });
      return;
    }
    refining = true;
    const t0 = performance.now();
    try {
      const modelId = String(msg.modelId || "Qwen2.5-3B-Instruct-q4f16_1-MLC");
      const systemPrompt = String(msg.systemPrompt || "").slice(0, MAX_PROMPT_CHARS);
      const userPrompt = String(msg.userPrompt || "").slice(0, MAX_PROMPT_CHARS);
      const eng = await ensureEngine(modelId);

      self.postMessage({
        type: "progress",
        progress: 0.95,
        text: `Running ${modelId} wall refinement...`,
      });

      const reply = await eng.chat.completions.create({
        messages: [
          { role: "system", content: systemPrompt },
          { role: "user", content: userPrompt },
        ],
        temperature: 0.1,
        max_tokens: 768,
      });

      const content = reply?.choices?.[0]?.message?.content || "";
      const walls = parseWallsFromLLMText(content);
      const elapsedMs = Math.round(performance.now() - t0);
      self.postMessage({
        type: "refined",
        modelId,
        walls,
        elapsedMs,
      });
    } catch (err) {
      self.postMessage({
        type: "error",
        error: err && err.message ? err.message : String(err),
      });
    } finally {
      refining = false;
    }
  }
});
