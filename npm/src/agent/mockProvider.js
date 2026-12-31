/** Local model implementing the same SDK v4 contract as the live providers. */
export function createMockProvider() {
  const provider = modelName => createMockModel(modelName);
  provider.languageModel = provider;
  return provider;
}

export function createMockModel(modelName = 'mock-model') {
  const usage = {
    inputTokens: { total: 10, noCache: 10, cacheRead: 0, cacheWrite: 0 },
    outputTokens: { total: 5, text: 5, reasoning: 0 },
  };
  const finishReason = { unified: 'stop', raw: 'stop' };
  return {
    specificationVersion: 'v4',
    modelId: `mock-${modelName}`,
    provider: 'mock',
    supportedUrls: {},
    async doGenerate() {
      return {
        content: [{ type: 'text', text: 'This is a mock response for testing' }],
        finishReason, usage, warnings: [],
      };
    },
    async doStream() {
      return { stream: new ReadableStream({
        start(controller) {
          controller.enqueue({ type: 'stream-start', warnings: [] });
          controller.enqueue({ type: 'text-start', id: '0' });
          controller.enqueue({ type: 'text-delta', id: '0', delta: 'Mock streaming response' });
          controller.enqueue({ type: 'text-end', id: '0' });
          controller.enqueue({ type: 'finish', finishReason, usage });
          controller.close();
        }
      }) };
    }
  };
}
