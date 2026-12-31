const providers = {
  google: {
    url: 'https://generativelanguage.googleapis.com/v1beta/decisions',
    key: 'GEMINI_API_KEY',
  },
  fireworks: {
    url: 'https://api.fireworks.ai/inference/v1/systemone',
    key: 'FIREWORKS_API_KEY',
  },
  typesafe: {
    url: 'https://api.typesafe.ai/v1/systemone',
    key: 'TYPESAFE_API_KEY',
  },
};

export class DecisionError extends Error {
  code;
  constructor(code, message) {
    super(message);
    this.code = code;
    this.name = 'DecisionError';
  }
}

function record(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function name(v) {
  return (
    typeof v === 'string' &&
    v.trim() !== '' &&
    !['__proto__', 'constructor', 'prototype'].includes(v)
  );
}

function configCheck(valid, message) {
  if (!valid) throw new DecisionError('config', message);
}

/** Structural validation never reads secrets or performs I/O. */
export function validateDecisionConfig(value) {
  configCheck(
    record(value) &&
      Object.keys(value).every((k) =>
        ['provider', 'model', 'endpoint_env', 'api_key_env', 'timeout_ms'].includes(k),
      ),
    'Invalid decision configuration',
  );
  configCheck(
    name(value.provider) && Object.hasOwn(providers, value.provider),
    'Unsupported decision provider',
  );
  configCheck(name(value.model) && /^[\w./:-]+$/.test(value.model), 'Expected a decision model ID');
  for (const ref of [value.endpoint_env, value.api_key_env]) {
    configCheck(
      ref === undefined || (typeof ref === 'string' && /^[A-Za-z_][A-Za-z_0-9]*$/.test(ref)),
      'Expected an environment variable name for the decision endpoint or key',
    );
  }
  configCheck(
    !value.endpoint_env || value.api_key_env,
    'A custom decision endpoint requires api_key_env',
  );
  const ms = value.timeout_ms;
  configCheck(
    ms === undefined ||
      (typeof ms === 'number' && Number.isInteger(ms) && ms > 0 && ms <= 2147483647),
    'Invalid decision timeout_ms',
  );
}

export function validateDecisionQuestions(value, provider) {
  configCheck(record(value), 'Expected a map of decision questions');
  const entries = Object.entries(value);
  const limit = provider === 'fireworks' ? 256 : 1000;
  configCheck(entries.length > 0 && entries.length <= limit, 'Invalid decision question count');
  for (const [id, q] of entries) {
    configCheck(
      name(id) &&
        record(q) &&
        Object.keys(q).every((k) => ['type', 'instructions', 'options'].includes(k)) &&
        name(q.instructions),
      'Invalid decision question or missing instructions',
    );
    if (q.type === 'boolean') {
      configCheck(q.options === undefined, 'Boolean decisions do not take options');
    } else {
      configCheck(
        q.type === 'choice' && record(q.options),
        'Expected a boolean or choice decision with options',
      );
      const choices = Object.entries(q.options);
      configCheck(
        choices.length >= 2 &&
          choices.length <= (provider === 'fireworks' ? 208 : 255) &&
          choices.every(([key, description]) => name(key) && name(description)),
        'Invalid decision choice options',
      );
    }
  }
}

function resolveConnection(config) {
  const provider = providers[config.provider];
  let url;
  try {
    url = new URL(config.endpoint_env ? process.env[config.endpoint_env] || '' : provider.url);
  } catch {
    throw new DecisionError('config', 'Missing or invalid decision endpoint');
  }
  const local = url.protocol === 'http:' && ['127.0.0.1', '[::1]'].includes(url.hostname);
  configCheck(
    (url.protocol === 'https:' || local) &&
      !url.username &&
      !url.password &&
      !url.search &&
      !url.hash,
    'Use an HTTPS decision endpoint without embedded credentials, query or fragment',
  );
  // Never forward the default provider credential to a custom endpoint.
  const key = config.api_key_env
    ? process.env[config.api_key_env]
    : process.env[provider.key] ||
      (config.provider === 'google' ? process.env.GOOGLE_API_KEY : undefined);
  configCheck(key?.trim(), 'Missing decision API key');
  return { url, key };
}

function check(valid) {
  // Errors can surface in chat or telemetry. Don't include payloads, remote errors, or URLs.
  if (!valid) throw new DecisionError('response', 'Invalid or incomplete decision response');
}

function probability(v) {
  check(typeof v === 'number' && v >= 0 && v <= 1);
  return v;
}

function tokens(v) {
  check(typeof v === 'number' && Number.isSafeInteger(v) && v >= 0);
  return v;
}
// Load only the selected decision provider.
// Fireworks exposes the TypeSafe System One protocol at its own origin.
async function decisionModel(config, url, key) {
  const google = config.provider === 'google';
  const createProvider = google
    ? (await import('@ai-sdk/google')).createGoogle
    : (await import('@ai-sdk/typesafe-ai')).createTypeSafeAi;
  const suffix = google ? '/decisions' : '/systemone';
  configCheck(url.href.endsWith(suffix), 'Expected decision endpoint ending in ' + suffix);
  const baseURL = url.href.slice(0, -suffix.length);
  return createProvider({
    apiKey: key,
    baseURL,
    // Providers own serialization, authentication, and transport. Restrict their
    // request to the exact configured endpoint, including on custom gateways.
    fetch(target, init) {
      if (String(target) !== url.href) {
        throw new DecisionError('config', 'Unexpected decision provider endpoint');
      }
      return globalThis.fetch(target, { ...init, redirect: 'error' });
    },
  }).decisionModel(config.model);
}

function parse(config, questions, result) {
  const { answers, usage } = result;
  // The normalized SDK result omits the provider's confidence, cache count
  // and whether a model id was actually reported or merely requested.
  const body = result.response.body;
  check(
    record(body?.answers) && Object.keys(body.answers).length === Object.keys(questions).length,
  );
  const model = body.model;
  const alias =
    config.provider === 'typesafe' && ['jev-latest', 'jev-preview'].includes(config.model);
  check(
    (config.provider === 'google' && model === undefined) ||
      model === config.model ||
      (alias && typeof model === 'string' && /^jev-\d+\.\d+\.\d+$/.test(model)),
  );
  const counts = {
    input_tokens: tokens(usage.inputTokens),
    output_tokens: tokens(usage.outputTokens),
  };
  const cached = body.usage?.cached_input_tokens;
  if (cached !== undefined) {
    check(tokens(cached) <= counts.input_tokens);
    counts.cached_input_tokens = cached;
  }
  const entries = Object.entries(questions).map(([id, question]) => {
    const answer = answers[id];
    check(answer?.type === question.type);
    const confidence = body.answers[id]?.confidence;
    const metadata = confidence == null ? {} : { confidence: probability(confidence) };
    if (question.type === 'boolean') {
      return [id, { type: 'boolean', probability: probability(answer.probability), ...metadata }];
    }
    const { choice, probabilities } = answer;
    // Probe requires a full distribution even when the SDK permits a bare choice.
    check(record(probabilities) && Object.hasOwn(question.options, choice));
    const scores = Object.keys(question.options).map((key) => probability(probabilities[key]));
    check(
      Object.keys(probabilities).length === scores.length &&
        Math.abs(scores.reduce((sum, p) => sum + p, 0) - 1) < 0.01 &&
        probabilities[choice] === Math.max(...scores),
    );
    return [id, { type: 'choice', value: choice, probabilities, ...metadata }];
  });
  return {
    provider: config.provider,
    model: config.model,
    ...(model === undefined ? {} : { reported_model: model }),
    answers: Object.fromEntries(entries),
    usage: counts,
  };
}

// Decision providers use a different protocol from the chat FallbackManager.
// Only the caller's explicit alternate may receive the same input.
function transient(error) {
  if (error?.name !== 'AI_APICallError') return false;
  const status = error.statusCode;
  return status == null
    ? error.isRetryable === true
    : status === 408 || status === 429 || (status >= 500 && status < 600);
}

/** Score a batch once per allowed provider, with one shared time budget. */
export async function decide(config, input, questions, signal, fallbackConfig = false) {
  validateDecisionConfig(config);
  validateDecisionQuestions(questions, config.provider);
  configCheck(
    Number(process.versions.node.split('.')[0]) >= 22,
    'Decisions require Node.js 22 or newer',
  );
  let fallback;
  if (fallbackConfig !== false) {
    configCheck(
      record(fallbackConfig) &&
        Object.keys(fallbackConfig).length === 1 &&
        Array.isArray(fallbackConfig.providers) &&
        fallbackConfig.providers.length === 1,
      'Expected exactly one explicit decision fallback provider',
    );
    const alternate = fallbackConfig.providers[0];
    validateDecisionConfig(alternate);
    validateDecisionQuestions(questions, alternate.provider);
    if (process.env.DISABLE_FALLBACK !== '1') fallback = alternate;
  }
  let state;
  try {
    // Treat even an array that looks like SDK file parts as inert data.
    const value = JSON.parse(
      JSON.stringify(input, (_, item) => {
        if (typeof item === 'number' && !Number.isFinite(item)) throw new Error();
        return item;
      }),
    );
    if (value == null) throw new Error();
    state = typeof value === 'string' ? value : [{ type: 'json', value }];
  } catch {
    throw new DecisionError('input', 'Expected a JSON-serializable decision input');
  }
  const sdkQuestions = Object.fromEntries(
    Object.entries(questions).map(([id, q]) => [
      id,
      {
        type: q.type,
        instructions: q.instructions,
        ...(q.type === 'choice' ? { criteria: q.options } : {}),
      },
    ]),
  );
  const deadline = AbortSignal.timeout(config.timeout_ms ?? 10000);
  const combined = signal ? AbortSignal.any([signal, deadline]) : deadline;
  async function attempt(candidate) {
    combined.throwIfAborted();
    const { url, key } = resolveConnection(candidate);
    const [{ experimental_decide }, model] = await Promise.all([
      import('ai'),
      decisionModel(candidate, url, key),
    ]);
    combined.throwIfAborted();
    const result = await experimental_decide({
      model,
      state,
      questions: sdkQuestions,
      maxRetries: 0,
      abortSignal: combined,
    });
    combined.throwIfAborted();
    return parse(candidate, questions, result);
  }
  try {
    return await attempt(config).catch((error) => {
      if (!fallback || combined.aborted || !transient(error)) throw error;
      return attempt(fallback);
    });
  } catch (error) {
    if (signal?.aborted) throw new DecisionError('aborted', 'Decision request cancelled');
    if (deadline.aborted) throw new DecisionError('timeout', 'Decision request timed out');
    if (error instanceof DecisionError) throw error;
    if (error?.name === 'AI_InvalidArgumentError') {
      throw new DecisionError('input', 'Invalid decision input');
    }
    if (Number.isInteger(error?.statusCode) && error.statusCode >= 300) {
      throw new DecisionError('http', 'Decision provider returned HTTP ' + error.statusCode);
    }
    if (
      error?.statusCode === 200 ||
      /^AI_(InvalidResponseData|DecisionRefusal|TypeValidation|JSONParse)Error$/.test(error?.name)
    ) {
      throw new DecisionError('response', 'Invalid or incomplete decision response');
    }
    throw new DecisionError('transport', 'Decision provider request failed');
  }
}
