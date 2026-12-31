import { wrapLanguageModel } from 'ai';
import { isDeepStrictEqual } from 'node:util';

// The SDK can execute a named tool before the provider flushes the last
// tool's name. Delay the tool portion of this step until a clean stream end.
// A failed transform never flushes, so no sibling can race the correction.
export function guardToolBatch(model) {
  if (!['v3', 'v4'].includes(model?.specificationVersion)) return model;
  return wrapLanguageModel({
    model,
    middleware: {
      specificationVersion: 'v4',
      async wrapStream({ doStream, params }) {
        const result = await doStream();
        const pending = [];
        let finished = false;
        const stream = result.stream.pipeThrough(new TransformStream({
          transform(part, controller) {
            if (part.type === 'error') throw part.error;
            if (!pending.length && !part.type.startsWith('tool-')) {
              controller.enqueue(part);
              return;
            }
            if (part.type === 'finish') {
              const reason = part.finishReason.unified;
              finished = reason === 'tool-calls' || reason === 'stop';
            }
            pending.push(part);
          },
          flush(controller) {
            if (!pending.length) return;
            params.abortSignal?.throwIfAborted();
            if (!finished) throw new Error('Incomplete response: tool stream did not finish safely.');
            for (const part of pending) controller.enqueue(part);
          },
        }));
        return { ...result, stream };
      },
    },
  });
}

// Only a caller with a concrete output contract can opt in. A terminal stream
// error is not an invitation to replay the tool loop from its beginning.
export function recoveryReason(error, result, policy) {
  if (error) {
    if (error.name === 'AI_ToolChoiceViolationError') return 'tools-disabled';
    if (error.name === 'AI_InvalidResponseDataError' && /function\.name/.test(error.message)) {
      return 'missing-name';
    }
    throw error;
  }
  if (result?.lastStep?.finishReason === 'error') return 'stream-error';
  if (result?.lastStep?.finishReason === 'stop' && !policy.validate(result.finalText)) {
    return 'incomplete-output';
  }
}

// Scope a correction to reads evidenced by this turn. A configured read can
// also follow another configured read on the same MCP server (search -> get).
// Never infer the server from model-supplied text or a tool name prefix.
function relevantReads(options, policy, messages, firstRead) {
  const allowed = policy.readOnlyTools ?? [];
  if (firstRead || !allowed.length) return allowed;
  const used = new Set();
  const servers = new Set();
  for (const message of messages.slice(options.messages.length)) {
    if (message.role !== 'tool' || !Array.isArray(message.content)) continue;
    for (const { type, toolName, output } of message.content) {
      if (type !== 'tool-result' || !allowed.includes(toolName) ||
          !output || output.type?.startsWith('error') || !validRead(output.value)) continue;
      used.add(toolName);
      const server = options.tools[toolName]?.mcpServerName;
      if (server) servers.add(server);
    }
  }
  return allowed.filter(name => used.has(name) || servers.has(options.tools[name]?.mcpServerName));
}

function validRead(output) {
  return output != null && output.isError !== true && output.success !== false &&
    !(typeof output === 'string' && (!output.trim() || /^\s*<error\b/i.test(output)));
}

export function recoveryOptions(options, policy, messages, reason, firstRead = false) {
  const calls = messages.flatMap((m) =>
    m.role === 'assistant' && Array.isArray(m.content) ? m.content.filter((c) => c.type === 'tool-call') : [],
  );
  const reads = Object.create(null);
  let used = false;
  let rejected = false;
  if (reason === 'missing-name') {
    for (const name of relevantReads(options, policy, messages, firstRead)) {
      const tool = Object.hasOwn(options.tools, name) && options.tools[name];
      if (typeof tool?.execute !== 'function' || tool.type === 'provider') continue;
      reads[name] = {
        ...tool,
        execute: async (input, context) => {
          if (used || calls.some((c) => c.toolName === name && isDeepStrictEqual(c.input, input))) {
            rejected = true;
            throw new Error('Recovery allows one new read only.');
          }
          used = true;
          return tool.execute(input, { ...context, recoveryRead: true });
        },
      };
    }
  }
  const names = Object.keys(reads);
  if (firstRead && !names.length) return;
  const why = {
    'stream-error': 'The last model response ended in an error.',
    'missing-name': 'The previous tool request was malformed or lacked a function name.',
    'tools-disabled': 'A tool request was rejected because tools were disabled.',
    'incomplete-output': 'The previous answer did not meet the required output format.',
  };
  const feedback = [
    why[reason],
    'Keep completed results. Do not repeat actions or claim unconfirmed outcomes.',
    'Report pending actions as incomplete. A rejected request did not execute.',
    firstRead
      ? 'No tool results are available. Make exactly one relevant read using ' + names.join(', ') + ' before answering.'
      : names.length
      ? 'If essential, request one missing read using only ' +
        names.join(', ') +
        '. Otherwise answer directly.'
      : 'No more tools are available.',
    policy.instruction,
    'If required evidence is missing, reply INCOMPLETE. Do not invent results.',
  ].join(' ');
  let readEvidence;
  function accepted(steps) {
    if (firstRead || used) {
      const results = steps[0]?.toolResults;
      if (!used || results?.length !== 1 || !validRead(results[0].output)) return false;
    }
    return !rejected && steps.every(step =>
      (step.toolCalls ?? []).every(call => !call.invalid && Object.hasOwn(reads, call.toolName)) &&
      !(step.content ?? []).some(item => item.type === 'tool-error'),
    );
  }
  return {
    options: {
      ...options,
      messages: [...messages, { role: 'user', content: feedback }],
      tools: names.length ? reads : undefined,
      toolChoice: undefined,
      prepareStep: names.length
        ? ({ stepNumber, steps, messages: current }) => {
            if (!stepNumber) return {};
            // Save only the verified read, excluding the temporary instruction.
            // A tool request during synthesis must not cause a second dispatch.
            if (used && accepted(steps)) {
              readEvidence = [...messages, ...current.slice(messages.length + 1)];
            }
            return {
              activeTools: [],
              toolChoice: 'none',
              messages: [...current, { role: 'user', content: 'No more tools. Answer from completed results only. ' + policy.instruction }],
            };
          }
        : undefined,
      stopWhen: ({ steps }) => steps.length >= (names.length ? 2 : 1),
      output: undefined,
      maxRetries: 0,
    },
    accepted,
    finalEvidence(errorReason, starts) {
      if (rejected) return;
      if (errorReason === 'tools-disabled' && starts === 1) return readEvidence;
      if (errorReason === 'missing-name' && !firstRead && names.length && !used && starts === 0) return messages;
    },
  };
}
