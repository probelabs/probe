import { describe, test, expect, jest, beforeEach } from '@jest/globals';
import { ProbeAgent } from '../../src/agent/ProbeAgent.js';

describe('ProbeAgent finalText uses last step text (no planning preamble)', () => {
  const RECOVER_AFTER_ONE_RETRY = 1;
  const EXHAUST_AFTER_ONE_RETRY = 1;

  function createMockedAgent(options = {}) {
    const agent = new ProbeAgent({
      path: process.cwd(),
      model: 'test-model',
      ...options,
    });
    jest.spyOn(agent, 'getSystemMessage').mockResolvedValue('You are a test agent.');
    jest.spyOn(agent, 'prepareMessagesWithImages').mockImplementation(msgs => msgs);
    jest.spyOn(agent, '_buildThinkingProviderOptions').mockReturnValue(null);
    agent.provider = null;
    return agent;
  }

  function createMockStreamResult(fullText, steps, messages = []) {
    return {
      text: Promise.resolve(fullText),
      usage: Promise.resolve({ promptTokens: 10, completionTokens: 5 }),
      response: { messages: Promise.resolve(messages) },
      experimental_providerMetadata: undefined,
      steps: Promise.resolve(steps),
    };
  }

  function createNoOutputError() {
    const error = new Error('No output generated. Check the stream for errors.');
    error.name = 'AI_NoOutputGeneratedError';
    return error;
  }

  function mockStreamText(agent, result) {
    return jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (_options, consumeResult) => {
      return consumeResult ? await consumeResult(result) : result;
    });
  }

  function mockStreamTextWithRetry(agent, results) {
    let attempts = 0;
    const retryManager = agent._createRetryManager();
    const spy = jest.spyOn(agent, 'streamTextWithRetryAndFallback').mockImplementation(async (_options, consumeResult) => {
      return await retryManager.executeWithRetry(
        async () => {
          const result = results[Math.min(attempts, results.length - 1)];
          attempts += 1;
          return consumeResult ? await consumeResult(result) : result;
        },
        { provider: 'test', model: 'test-model' }
      );
    });

    return { spy, getAttempts: () => attempts };
  }

  test('single-step response uses result.text as-is', async () => {
    const agent = createMockedAgent();
    const singleStep = [{ text: 'The final answer.', toolCalls: [], finishReason: 'stop' }];

    mockStreamText(agent, createMockStreamResult('The final answer.', singleStep));

    const result = await agent.answer('What is this?');
    expect(result).toBe('The final answer.');
    jest.restoreAllMocks();
  });

  test('multi-step response returns only last step text, not planning preamble', async () => {
    const agent = createMockedAgent();
    const steps = [
      { text: 'Let me search for relevant code...', toolCalls: [{ toolName: 'search' }], finishReason: 'tool-calls' },
      { text: "I've gathered sufficient data. Now analyzing...", toolCalls: [{ toolName: 'extract' }], finishReason: 'tool-calls' },
      { text: 'Rate limiting in Tyk is implemented via the RateLimitMiddleware in middleware/rate_limit.go.', toolCalls: [], finishReason: 'stop' },
    ];
    // result.text concatenates all steps
    const fullText = steps.map(s => s.text).join('');

    mockStreamText(agent, createMockStreamResult(fullText, steps));

    const result = await agent.answer('How is rate limiting implemented?');
    // Should only contain the last step's text, not the planning preamble
    expect(result).toBe('Rate limiting in Tyk is implemented via the RateLimitMiddleware in middleware/rate_limit.go.');
    expect(result).not.toContain('Let me search');
    expect(result).not.toContain('gathered sufficient data');
    jest.restoreAllMocks();
  });

  test('empty final step must not expose a prior planning message', async () => {
    const agent = createMockedAgent();
    const steps = [
      { text: 'Searching...', toolCalls: [{ toolName: 'search' }], finishReason: 'tool-calls' },
      { text: '', toolCalls: [], finishReason: 'stop' },
    ];

    mockStreamText(agent, createMockStreamResult('Searching...', steps));

    const result = await agent.answer('Find something');
    // SDK aggregated text can still contain an earlier plan after an empty final step.
    expect(result).toBe('');
    jest.restoreAllMocks();
  });

  test('empty steps array uses result.text', async () => {
    const agent = createMockedAgent();

    mockStreamText(agent, createMockStreamResult('Direct answer', []));

    const result = await agent.answer('Simple question');
    expect(result).toBe('Direct answer');
    jest.restoreAllMocks();
  });

  test('retries when result.steps rejects with NoOutputGeneratedError', async () => {
    const agent = createMockedAgent({
      retry: {
        maxRetries: RECOVER_AFTER_ONE_RETRY,
        initialDelay: 0,
        maxDelay: 0,
        backoffFactor: 1,
        jitter: false,
      },
    });
    const { spy: streamSpy, getAttempts } = mockStreamTextWithRetry(agent, [
      {
        text: Promise.resolve(''),
        usage: Promise.resolve({ promptTokens: 10, completionTokens: 0 }),
        response: { messages: Promise.resolve([]) },
        experimental_providerMetadata: undefined,
        steps: Promise.reject(createNoOutputError()),
      },
      createMockStreamResult('Recovered answer', [
        { text: 'Recovered answer', toolCalls: [], finishReason: 'stop' },
      ]),
    ]);

    const result = await agent.answer('Simple greeting');

    expect(result).toBe('Recovered answer');
    expect(streamSpy).toHaveBeenCalledTimes(1);
    expect(getAttempts()).toBe(2);
    jest.restoreAllMocks();
  });

  test('retries when provider resolves empty steps and empty text', async () => {
    const agent = createMockedAgent({
      retry: {
        maxRetries: RECOVER_AFTER_ONE_RETRY,
        initialDelay: 0,
        maxDelay: 0,
        backoffFactor: 1,
        jitter: false,
      },
    });
    const { spy: streamSpy, getAttempts } = mockStreamTextWithRetry(agent, [
      createMockStreamResult('', []),
      createMockStreamResult('Recovered from empty stream', [
        { text: 'Recovered from empty stream', toolCalls: [], finishReason: 'stop' },
      ]),
    ]);

    const result = await agent.answer('Simple greeting');

    expect(result).toBe('Recovered from empty stream');
    expect(streamSpy).toHaveBeenCalledTimes(1);
    expect(getAttempts()).toBe(2);
    jest.restoreAllMocks();
  });

  test('stops retrying NoOutputGeneratedError after retry budget is exhausted', async () => {
    const agent = createMockedAgent({
      retry: {
        maxRetries: EXHAUST_AFTER_ONE_RETRY,
        initialDelay: 0,
        maxDelay: 0,
        backoffFactor: 1,
        jitter: false,
      },
    });
    const { spy: streamSpy, getAttempts } = mockStreamTextWithRetry(agent, [
      {
        text: Promise.resolve(''),
        usage: Promise.resolve({ promptTokens: 10, completionTokens: 0 }),
        response: { messages: Promise.resolve([]) },
        experimental_providerMetadata: undefined,
        steps: Promise.reject(createNoOutputError()),
      },
    ]);

    await expect(agent.answer('Simple greeting')).rejects.toThrow(
      'Failed to get response from AI model. No output generated.'
    );
    expect(streamSpy).toHaveBeenCalledTimes(1);
    expect(getAttempts()).toBe(2);
    jest.restoreAllMocks();
  });
});
