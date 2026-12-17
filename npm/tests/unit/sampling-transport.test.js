import { afterEach, expect, jest, test } from "@jest/globals";
import { ProbeAgent } from "../../src/agent/ProbeAgent.js";

const original = process.env;
let agent;
afterEach(async () => {
  await agent?.cleanup();
  agent = undefined;
  jest.restoreAllMocks();
  process.env = original;
});

test.each([
  [undefined, undefined, 1, undefined],
  [0, "low", 0, "low"],
  [0.3, "high", 0.3, "high"],
  [1, 16384, 1, 16384],
])(
  "compatible stream sends temperature %s and effort %s on recovery too",
  async (temperature, thinkingEffort, temp, effort) => {
    process.env = {
      PATH: original.PATH,
      HOME: original.HOME,
      OPENAI_API_KEY: "test",
      OPENAI_API_URL: "https://example.invalid/v1",
      DISABLE_FALLBACK: "1",
    };
    const bodies = [];
    jest.spyOn(global, "fetch").mockImplementation(async (url, init) => {
      bodies.push(JSON.parse(init.body));
      const choice =
        bodies.length === 1
          ? { delta: {}, finish_reason: "length" }
          : { delta: { content: "ok" }, finish_reason: "stop" };
      const event = {
        id: "fixture",
        model: "test",
        created: 1,
        choices: [{ index: 0, ...choice }],
      };
      return new Response(
        "data: " + JSON.stringify(event) + "\n\ndata: [DONE]\n\n",
        { headers: { "content-type": "text/event-stream" } },
      );
    });
    agent = new ProbeAgent({
      provider: "openai",
      model: "test",
      temperature,
      thinkingEffort,
      disableMermaidValidation: true,
    });
    agent._buildNativeTools = () => ({});
    await agent.answer("test", [], {
      lengthRecovery: {
        instruction: "Return a final answer",
        validate: (text) => text,
      },
    });
    expect(bodies).toHaveLength(2);
    for (const body of bodies) {
      expect(body.temperature).toBe(temp);
      expect(body.reasoning_effort).toBe(effort);
      expect(body.max_tokens).toBeUndefined();
    }
  },
);

test("native OpenAI keeps named efforts and does not receive raw budgets", () => {
  expect(
    ProbeAgent.prototype._buildThinkingProviderOptions.call(
      { apiType: "openai", thinkingEffort: 16384 },
      undefined,
      "openai.chat",
    ),
  ).toEqual({ openai: { reasoningEffort: "high" } });
});
test.each([-0.1, 2.1, NaN, Infinity])(
  "rejects invalid temperature %s",
  (temperature) => {
    expect(() => new ProbeAgent({ temperature })).toThrow(/temperature/);
  },
);

test.each([
  [undefined, 0.6],
  [0, 0],
  [1, 1],
])("explicit temperature %s overrides environment", (temperature, expected) => {
  process.env = {
    PATH: original.PATH,
    HOME: original.HOME,
    OPENAI_API_KEY: "fake",
    PROBE_TEMPERATURE: "0.6",
  };
  agent = new ProbeAgent({ provider: "openai", model: "test", temperature });
  expect(agent.temperature).toBe(expected);
});
