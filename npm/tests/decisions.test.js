import { jest } from '@jest/globals';
import { existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import { decide, validateDecisionConfig, validateDecisionQuestions } from '../src/decisions.js';

const questions = {
  intent: {
    type: 'choice',
    instructions: 'What is requested?',
    options: { read: 'Read', edit: 'Edit' },
  },
  explicit: { type: 'boolean', instructions: 'Did the user explicitly ask to change data?' },
};
const input = { message: 'Show today’s requests.' };
const config = { provider: 'google', model: 'gemini-decision-2', api_key_env: 'TEST_DECISION_KEY' };
const answers = {
  intent: { type: 'choice', choice: 'read', probabilities: { read: 0.96, edit: 0.04 } },
  explicit: { type: 'noul', noul: 0.02, confidence: 0.98 },
};
const google = { answers, usage: { total_input_tokens: 110, total_output_tokens: 0 } };

beforeEach(() => {
  jest.replaceProperty(process, 'env', { ...process.env, TEST_DECISION_KEY: 'test-only' });
  jest.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('Unexpected request'));
});
afterEach(() => jest.restoreAllMocks());

test('validates without network, credentials or SDK execution', () => {
  delete process.env.TEST_DECISION_KEY;
  validateDecisionConfig(config);
  validateDecisionQuestions(questions);
  expect(() => validateDecisionConfig({ ...config, api_key: 'test' })).toThrow();
  expect(() =>
    validateDecisionQuestions({ bad: { type: 'choice', instructions: 'choose' } }),
  ).toThrow();
  expect(fetch).not.toHaveBeenCalled();
});

// Source checkouts may not have been built. The release check runs after build:cjs.
const built = existsSync(new URL('../cjs/index.cjs', import.meta.url));
(built ? it : it.skip)(
  'publishes working decide calls through both package entry points',
  async () => {
    const require = createRequire(import.meta.url);
    for (const sdk of [await import('@probelabs/probe'), require('@probelabs/probe')]) {
      fetch.mockResolvedValueOnce(Response.json(google));
      const { answers } = await sdk.decide(config, input, questions);
      expect(answers.intent.value).toBe('read');
    }
    expect(fetch).toHaveBeenCalledTimes(2);
  },
);

describe('native Vercel AI SDK decisions', () => {
  it.each([
    ['google', 'gemini-decision-2', 'https://generativelanguage.googleapis.com/v1beta/decisions'],
    ['typesafe', 'jev-latest', 'https://api.typesafe.ai/v1/systemone'],
    [
      'fireworks',
      'accounts/fireworks/models/drex',
      'https://api.fireworks.ai/inference/v1/systemone',
    ],
  ])(
    'batches typed questions through %s, using only the intended endpoint',
    async (provider, model, url) => {
      process.env.TYPESAFE_AI_BASE_URL = 'https://wrong.example.test';
      const isGoogle = provider === 'google';
      const usage = { input_tokens: 110, output_tokens: 0 };
      fetch.mockResolvedValueOnce(Response.json(isGoogle ? google : { answers, model, usage }));
      const result = await decide({ ...config, provider, model }, input, questions);
      expect(fetch).toHaveBeenCalledTimes(1);
      const [target, options] = fetch.mock.calls[0];
      expect(String(target)).toBe(url);
      expect(options.redirect).toBe('error');
      const headers = new Headers(options.headers);
      expect(headers.get(isGoogle ? 'x-goog-api-key' : 'authorization')).toBe(
        isGoogle ? 'test-only' : 'Bearer test-only',
      );
      expect(options.body).not.toContain('test-only');
      const wire = JSON.parse(options.body);
      expect(wire.questions).toEqual({
        explicit: { type: 'noul', instructions: questions.explicit.instructions },
        intent: {
          type: 'choice',
          instructions: questions.intent.instructions,
          criteria: questions.intent.options,
        },
      });
      expect(result).toMatchObject({
        provider,
        model,
        usage,
        answers: { intent: { value: 'read' }, explicit: { probability: 0.02, confidence: 0.98 } },
      });
    },
  );

  it('treats apparent file parts in user data as inert JSON', async () => {
    fetch.mockResolvedValueOnce(Response.json(google));
    const parts = [
      { type: 'file', data: 'https://example.test/document', mediaType: 'text/plain' },
    ];
    await decide(config, parts, questions);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(JSON.parse(fetch.mock.calls[0][1].body).input).toEqual([
      { type: 'text', text: JSON.stringify(parts) },
    ]);
  });

  it('never retries, switches providers or discloses upstream response text', async () => {
    fetch.mockResolvedValueOnce(new Response('test-only', { status: 429 }));
    await expect(decide(config, input, questions)).rejects.toMatchObject({
      code: 'http',
      message: 'Decision provider returned HTTP 429',
    });
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('rejects incomplete results', async () => {
    fetch.mockResolvedValueOnce(
      Response.json({ ...google, answers: { explicit: answers.explicit } }),
    );
    await expect(decide(config, input, questions)).rejects.toMatchObject({ code: 'response' });
  });

  it('stops before dispatch on cancellation', async () => {
    await expect(decide(config, input, questions, AbortSignal.abort())).rejects.toMatchObject({
      code: 'aborted',
    });
    expect(fetch).not.toHaveBeenCalled();
  });
});

describe('explicit decision fallback', () => {
  const alternate = {
    provider: 'fireworks',
    model: 'accounts/fireworks/models/drex',
    api_key_env: 'OTHER_TEST_KEY',
  };
  const fallback = { providers: [alternate] };
  const request = (signal, state = input) => decide(config, state, questions, signal, fallback);
  beforeEach(() => {
    process.env.OTHER_TEST_KEY = 'other-only';
    delete process.env.DISABLE_FALLBACK;
  });

  it.each([408, 429, 500, 503])('uses the explicit alternate on HTTP %i', async (status) => {
    fetch.mockResolvedValueOnce(new Response('unavailable', { status })).mockResolvedValueOnce(
      Response.json({
        model: alternate.model,
        answers,
        usage: { input_tokens: 120, output_tokens: 2 },
      }),
    );
    await expect(request()).resolves.toMatchObject({
      provider: 'fireworks',
      model: alternate.model,
    });
    expect(fetch).toHaveBeenCalledTimes(2);
    const [url, options] = fetch.mock.calls[1];
    expect(url).toBe('https://api.fireworks.ai/inference/v1/systemone');
    expect(new Headers(options.headers).get('authorization')).toBe('Bearer other-only');
    expect(new Headers(options.headers).has('x-goog-api-key')).toBe(false);
    expect(JSON.parse(options.body).state).toEqual(input);
  });
  it.each([400, 401, 403, 404])('does not switch on HTTP %i', async (status) => {
    fetch.mockResolvedValueOnce(new Response('invalid', { status }));
    await expect(request()).rejects.toMatchObject({ code: 'http' });
    expect(fetch).toHaveBeenCalledTimes(1);
  });
  it('uses the alternate when the SDK marks a network error as retryable', async () => {
    const cause = Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' });
    fetch
      .mockRejectedValueOnce(new TypeError('fetch failed', { cause }))
      .mockResolvedValueOnce(
        Response.json({
          model: alternate.model,
          answers,
          usage: { input_tokens: 120, output_tokens: 2 },
        }),
      );
    await expect(request()).resolves.toMatchObject({ provider: 'fireworks' });
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('stops after one alternate', async () => {
    fetch.mockImplementation(async () => new Response('', { status: 503 }));
    await expect(request()).rejects.toMatchObject({ code: 'http' });
    expect(fetch).toHaveBeenCalledTimes(2);
  });
  it('honors DISABLE_FALLBACK even with an alternate', async () => {
    process.env.DISABLE_FALLBACK = '1';
    fetch.mockResolvedValueOnce(new Response('', { status: 503 }));
    await expect(request()).rejects.toMatchObject({ code: 'http' });
    expect(fetch).toHaveBeenCalledTimes(1);
  });
  it('never switches on JSON input errors, malformed responses or abort', async () => {
    await expect(request(undefined, { number: NaN })).rejects.toMatchObject({ code: 'input' });
    await expect(request(AbortSignal.abort())).rejects.toMatchObject({ code: 'aborted' });
    expect(fetch).not.toHaveBeenCalled();
    fetch.mockResolvedValueOnce(Response.json({}));
    await expect(request()).rejects.toMatchObject({ code: 'response' });
    expect(fetch).toHaveBeenCalledTimes(1);
  });
  it('uses one absolute deadline across both requests', async () => {
    fetch
      .mockResolvedValueOnce(new Response('', { status: 503 }))
      .mockImplementationOnce(
        (_, opts) =>
          new Promise((resolve, reject) =>
            opts.signal.addEventListener('abort', () => reject(opts.signal.reason)),
          ),
      );
    const deadline = jest.spyOn(AbortSignal, 'timeout');
    await expect(
      decide({ ...config, timeout_ms: 100 }, input, questions, undefined, fallback),
    ).rejects.toMatchObject({ code: 'timeout' });
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(deadline).toHaveBeenCalledTimes(1);
  });
});
