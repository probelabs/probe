import { PassThrough } from 'node:stream';
import { EventEmitter } from 'node:events';
import { format, stripVTControlCharacters } from 'node:util';
import { jest, describe, test, expect, beforeEach } from '@jest/globals';
import { fileURLToPath } from 'url';
import { dirname, resolve } from 'path';
import { ParameterError, formatErrorForAI } from '../../src/utils/error-types.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const searchModulePath = resolve(__dirname, '../../src/search.js');
const extractModulePath = resolve(__dirname, '../../src/extract.js');
const utilsModulePath = resolve(__dirname, '../../src/utils.js');
const pathValidationModulePath = resolve(__dirname, '../../src/utils/path-validation.js');

const mockExecFile = jest.fn();
const mockSpawn = jest.fn();
const mockGetCleanEnv = jest.fn(() => ({}));
const mockGetBinaryPath = jest.fn(async () => '/mock/probe');
const mockValidateCwdPath = jest.fn(async () => '/tmp');

const mockBuildCliArgs = jest.fn((options, flagMap) => {
  const cliArgs = [];
  for (const [key, flag] of Object.entries(flagMap)) {
    if (!(key in options)) continue;
    const value = options[key];
    if (typeof value === 'boolean') {
      if (value) cliArgs.push(flag);
    } else if (Array.isArray(value)) {
      for (const item of value) {
        cliArgs.push(flag, item);
      }
    } else if (value !== undefined && value !== null) {
      cliArgs.push(flag, value.toString());
    }
  }
  return cliArgs;
});

jest.unstable_mockModule('child_process', () => ({
  execFile: mockExecFile,
  exec: jest.fn(() => { throw new Error('unexpected shell launch'); }),
  spawn: mockSpawn
}));

jest.unstable_mockModule('util', () => ({
  stripVTControlCharacters,
  promisify: jest.fn((fn) => fn)
}));

jest.unstable_mockModule(utilsModulePath, () => ({
  getBinaryPath: mockGetBinaryPath,
  getCleanEnv: () => ({}),
  buildCliArgs: mockBuildCliArgs,
  getCleanEnv: mockGetCleanEnv,
  escapeString: (value) => `'${value}'`
}));

jest.unstable_mockModule(pathValidationModulePath, () => ({
  validateCwdPath: mockValidateCwdPath
}));

const { search, searchPage } = await import(searchModulePath);
const { extract } = await import(extractModulePath);

describe('search/extract format and lsp flags', () => {
  beforeEach(() => {
    jest.clearAllMocks();
    mockGetBinaryPath.mockResolvedValue('/mock/probe');
    mockValidateCwdPath.mockResolvedValue('/tmp');
  });

  test('preserves root boundaries in object calls and literal strings in positional calls', async () => {
    mockExecFile.mockResolvedValue({ stdout: 'ok', stderr: '' });
    const path = Object.freeze(['one folder', '-second', 'a,b']);
    await search({ query: 'needle', path });
    await search('needle', 'one folder,a,b');
    expect(mockExecFile.mock.calls[0][1].slice(-5)).toEqual(['--', 'needle', ...path]);
    expect(mockExecFile.mock.calls[1][1].slice(-3)).toEqual(['--', 'needle', 'one folder,a,b']);
  });

  test('rejects empty or malformed root lists before starting the binary', async () => {
    for (const path of [[], ['src', ''], [false], [null], new Array(1)]) {
      await expect(search({ query: 'needle', path })).rejects.toThrow('Path is required');
    }
    expect(mockGetBinaryPath).not.toHaveBeenCalled();
  });

  test('keeps native debug output out of the plan pagination cursor only', async () => {
    const options = { path: '.', query: 'needle', session: 'page' };
    for (const fn of [searchPage, search]) {
      mockGetCleanEnv.mockReturnValueOnce({ DEBUG: '1', PATH: '/bin' });
      mockExecFile.mockResolvedValueOnce({ stdout: 'No results found.', stderr: '' });
      await fn(options);
    }
    expect(mockExecFile.mock.calls[0][2].env).toEqual({ PATH: '/bin' });
    expect(mockExecFile.mock.calls[1][2].env).toEqual({ DEBUG: '1', PATH: '/bin' });
  });

  test.each([
    ['Error adding results to cache: permission denied', true],
    ['Using BM25 ranking\nError adding merged results to cache: not a directory', true],
    ['Using BM25 ranking\r\nError caching displayed results: not a directory\r\n', true],
    ['Warning: Error caching displayed results: quoted diagnostic', false],
    ['Error checking cache: permission denied', false],
    ['Using BM25 ranking', false],
    ['', false]
  ])('reports native cache write failure to the paging loop: %s', async (stderr, cacheFailed) => {
    const stdout = 'File: a.py\n1    # Error adding results to cache: inside source\nError caching displayed results: stdout only';
    mockExecFile.mockResolvedValueOnce({ stdout, stderr });
    const options = { path: '.', query: 'needle', session: 'page' };
    await expect(searchPage(options)).resolves.toEqual({ text: stdout, cacheFailed });
    mockExecFile.mockResolvedValueOnce({ stdout, stderr });
    await expect(search(options)).resolves.toBe(stdout);
  });

  test.each([
    [{ json: true }, false],
    [{ format: 'json' }, false],
    [{ format: 'xml' }, false],
    [{ format: 'outline-xml' }, false],
    [{ format: 'outline', json: true }, true],
    [{}, true]
  ])('keeps native debug text out of structured stdout with %j', async (params, debug) => {
    mockGetCleanEnv.mockReturnValueOnce({ DEBUG: '1', PATH: '/bin' });
    mockExecFile.mockResolvedValueOnce({ stdout: '{}', stderr: '' });
    await search({ path: '.', query: 'needle', ...params });
    const { env } = mockExecFile.mock.calls[0][2];
    expect(env).toEqual(debug ? { DEBUG: '1', PATH: '/bin' } : { PATH: '/bin' });
  });

  test('accepts frozen JSON options and leaves reused format and defaults alone', async () => {
    const options = { path: '.', query: 'needle', format: 'json' };
    const data = { results: [], summary: { count: 0 } };
    for (const params of [Object.freeze({ ...options }), options]) {
      mockExecFile.mockResolvedValueOnce({ stdout: JSON.stringify(data), stderr: '' });
      await expect(search(params)).resolves.toEqual(data);
      expect(params).toEqual({ path: '.', query: 'needle', format: 'json' });
    }
    delete options.format;
    mockExecFile.mockResolvedValueOnce({ stdout: 'plain', stderr: '' });
    await expect(search(options)).resolves.toBe('plain');
    expect(mockExecFile.mock.calls[2][1]).not.toContain('--format');
  });

  test('an explicit text format wins over the JSON flag', async () => {
    const stdout = 'Session ID: test\nFile: example.py\n';
    mockExecFile.mockResolvedValueOnce({ stdout, stderr: '' });
    const log = jest.spyOn(console, 'error').mockImplementation(() => {});
    try {
      await expect(search({ path: '.', query: 'needle', session: 'test', json: true, format: 'outline' }))
        .resolves.toBe(stdout);
      expect(log).not.toHaveBeenCalled();
    } finally {
      log.mockRestore();
    }
  });

  const page = { results: [{ code: 'Session ID: embedded\n}\n{' }], summary: { count: 1 } };
  const generated = 'abcd (generated - ALWAYS USE IT in future sessions for caching)';
  const notice = '\n\nFiltered already-seen blocks (session deduplication): 2\n';

  test('reusing SDK options does not turn a fresh lookup into an ambient session', async () => {
    const prior = process.env.PROBE_SESSION_ID;
    process.env.PROBE_SESSION_ID = 'ambient';
    try {
      const options = { path: '.', query: 'needle', json: true };
      for (let i = 0; i < 2; i++) {
        mockExecFile.mockResolvedValueOnce({ stdout: JSON.stringify(page), stderr: '' });
        await expect(search(options)).resolves.toEqual(page);
        const [, args, call] = mockExecFile.mock.calls[i];
        expect(args).not.toContain('--session');
        expect(call.env.PROBE_SESSION_ID).toBeUndefined();
        expect(options.session).toBeUndefined();
      }
    } finally {
      if (prior === undefined) delete process.env.PROBE_SESSION_ID;
      else process.env.PROBE_SESSION_ID = prior;
    }
  });

  test.each([
    ['named', 'named', 'named', ''],
    ['spaces & punctuation', 'spaces & punctuation', 'spaces & punctuation', notice],
    ['new', generated, 'abcd', ''],
    ['', generated, 'abcd', notice],
    [generated, generated, generated, notice]
  ])('search returns the active session for %j', async (session, header, id, suffix) => {
    const stdout = `Session ID: ${header}\n${JSON.stringify(page)}${suffix}`;
    mockExecFile.mockResolvedValueOnce({ stdout, stderr: '' });
    const result = await search({ path: '.', query: 'needle', json: true, session });
    expect(result).toEqual({ ...page, session: id });
    expect(mockExecFile).toHaveBeenCalledTimes(1);
  });

  test('search handles CRLF and empty JSON pages', async () => {
    const empty = { results: [], summary: { count: 0 } };
    const stdout = `Session ID: test\r\n${JSON.stringify(empty)}\r\n`;
    mockExecFile.mockResolvedValueOnce({ stdout, stderr: '' });
    await expect(search({ path: '.', query: 'needle', format: 'json', session: 'test' }))
      .resolves.toEqual({ ...empty, session: 'test' });
  });

  test.each([page, { ...page, session: 'test' }, ['file.rs']])(
    'search preserves clean JSON %j', async (clean) => {
      mockExecFile.mockResolvedValueOnce({ stdout: JSON.stringify(clean), stderr: '' });
      await expect(search({ path: '.', query: 'needle', json: true, session: 'test' })).resolves.toEqual(clean);
    }
  );

  test.each([
    ['test', `Session ID: other\n${JSON.stringify(page)}`],
    ['new', `Session ID: abcd\n${JSON.stringify(page)}`],
    ['test', `Session ID: test\n${JSON.stringify(page)}\nwarning\n`],
    ['test', `Session ID: test\n${JSON.stringify({ ...page, session: 'other' })}`],
    ['test', 'Session ID: test\n{"results": [], "summary": {"count": 1}}'],
    ['test', 'Session ID: test\n{"truncated":'],
    ['test', 'Session ID: test'],
    ['test', `Session ID: test\n${JSON.stringify(page)}${notice.replace(': 2', ': 0')}`],
    [undefined, `Session ID: test\n${JSON.stringify(page)}`]
  ])('search preserves unexpected output for %j', async (session, stdout) => {
    mockExecFile.mockResolvedValueOnce({ stdout, stderr: '' });
    const log = jest.spyOn(console, 'error').mockImplementation(() => {});
    try {
      await expect(search({ path: '.', query: 'needle', json: true, session })).resolves.toBe(stdout);
      expect(log).toHaveBeenCalledTimes(1);
    } finally {
      log.mockRestore();
    }
  });

  test.each([
    [2, "error: invalid value '1.5' for '--timeout <TIMEOUT>'", 'parameter_error'],
    [2, "error: unexpected argument '--bad' found", 'parameter_error'],
    [2, "error: the argument '--json' cannot be used with '--outline'", 'parameter_error'],
    [2, "\x1b[31merror:\x1b[0m unexpected value for '--flag'", 'parameter_error'],
    [1, 'Error: Search operation timed out after 30 seconds.', 'timeout_error'],
    [1, 'Search operation timed out after 30 seconds', 'timeout_error'],
    [1, 'Error: failed\n\nCaused by:\n    Search operation timed out after 30 seconds', 'timeout_error'],
    [1, '\x1b[31mError:\x1b[0m Search operation timed out after 30 seconds.', 'timeout_error'],
    [1, 'Permission denied: /tmp/timeout', 'path_error'],
    [1, 'Error: network_429_timeout failed', 'internal_error']
  ])('search distinguishes CLI exits from the timeout flag: %s %s', async (code, stderr, category) => {
    const cause = Object.assign(
      new Error(`Command failed: probe search --timeout 30 private-query\n${stderr}`),
      { code, stderr: stderr + '\n' }
    );
    mockExecFile.mockRejectedValueOnce(cause);
    const err = await search({ path: '/repo', query: 'private-query' }).catch(e => e);
    expect(err).toMatchObject({ category, message: stderr.replace(/\x1b\[\d+m/g, ''), details: { code } });
    expect(err.originalError).toBe(cause);
    expect(err.toXml()).not.toContain('\x1b');
    expect(err.toXml()).not.toContain('private-query');
  });

  test.each([
    'Error: Query cannot be empty',
    'Error: Vague query format detected. When using --strict-elastic-syntax:\n- Use explicit AND/OR operators',
    "Error: Term 'foo_bar\nbar' contains special characters (snake_case, camelCase, etc.) and should be wrapped in quotes.",
    "Error: Term 'timeout_429' contains special characters (snake_case, camelCase, etc.) and should be wrapped in quotes."
  ])('strict syntax failures give a corrective action: %s', async stderr => {
    const cause = Object.assign(new Error('Command failed: probe search --timeout 30'), {
      code: 1, stderr, stdout: 'partial-output'
    });
    mockExecFile.mockRejectedValueOnce(cause);
    const err = await search({ path: '/repo', query: 'needle', strictElasticSyntax: true }).catch(e => e);
    expect(err).toMatchObject({
      category: 'parameter_error', recoverable: true, message: stderr, details: { code: 1 }
    });
    expect(err.suggestion).toContain('AND or OR');
    expect(err.toXml()).toContain(`<suggestion>${err.suggestion}</suggestion>`);
    expect(err.originalError).toBe(cause);
    expect(JSON.stringify(err)).not.toContain('partial-output');
  });

  test.each([
    [false, 1, 'Error: Query cannot be empty', 'internal_error'],
    [true, 1, 'Error: worker failed\nError: Query cannot be empty', 'internal_error'],
    [true, 1, 'Error: Search operation timed out after 30 seconds', 'timeout_error'],
    [true, 1, 'Error: Permission denied', 'path_error'],
    [true, 3, 'Error: Query cannot be empty', 'internal_error']
  ])('limits strict syntax handling to validator errors: %s %s %s', async (strictElasticSyntax, code, stderr, category) => {
    mockExecFile.mockRejectedValueOnce(Object.assign(new Error('Command failed: probe search --timeout 30'), { code, stderr }));
    await expect(search({ path: '/repo', query: 'needle', strictElasticSyntax }))
      .rejects.toMatchObject({ category, details: { code } });
  });

  test('termination preserves the native diagnostic without echoing the command', async () => {
    const crash = Object.assign(new Error('Command failed: probe search private-query'), {
      signal: 'SIGABRT', killed: false, code: null, stderr: 'fatal runtime error: out of memory\n'
    });
    mockExecFile.mockRejectedValueOnce(crash);
    const err = await search({ path: '/repo', query: 'private-query' }).catch(e => e);
    expect(err).toMatchObject({ category: 'internal_error', details: { signal: 'SIGABRT' } });
    expect(err.originalError).toBe(crash);
    expect(err.message).toContain('fatal runtime error: out of memory');
    expect(err.toXml()).not.toContain('private-query');
  });

  test('a buffer limit killing the subprocess is not a timeout', async () => {
    const limit = Object.assign(new Error('stdout maxBuffer length exceeded'), {
      code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER', killed: true, signal: 'SIGTERM'
    });
    mockExecFile.mockRejectedValueOnce(limit);
    await expect(search({ path: '/repo', query: 'test' })).rejects.toMatchObject({
      category: 'internal_error', recoverable: true, message: 'stdout maxBuffer length exceeded', originalError: limit
    });
  });

  test.each([
    [{code: 'ETIMEDOUT'}, 'timeout_error'],
    [{killed: true}, 'timeout_error'],
    [{code: 'ENOENT'}, 'path_error'],
    [{signal: 'SIGTERM'}, 'internal_error']
  ])('search preserves process failures: %j', async (failure, category) => {
    mockExecFile.mockRejectedValueOnce(Object.assign(new Error('process failed'), failure));
    await expect(search({ path: '/repo', query: 'needle' })).rejects.toMatchObject({category});
  });

  test.each([
    { code: 'ETIMEDOUT', killed: true },
    { code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER', killed: true },
    { signal: 'SIGTERM' },
    { code: 2, stderr: 'error: invalid option' },
    { code: 1, stderr: 'Permission denied' },
    { code: 1, stderr: 'Search operation timed out after 30 seconds' },
    { code: 1, stderr: 'unexpected failure' }
  ])('keeps raw process output out of ordinary logs and JSON: %j', async failure => {
    const cause = Object.assign(new Error('process failed'), failure, {
      cmd: 'probe search command-marker',
      stdout: 'source-marker' + 'x'.repeat(50000)
    });
    mockExecFile.mockRejectedValueOnce(cause);
    const err = await search({ path: '/repo', query: 'needle' }).catch(e => e);
    expect(err.originalError).toBe(cause);
    for (const text of [format(err), JSON.stringify(err), err.toXml()]) {
      expect(text).not.toMatch(/source-marker|command-marker/);
    }
  });

  test.each([[''], [[]], [['']], [undefined]])('search rejects a missing first query %j before launch', async query => {
    await expect(search({ path: '/repo', query, strictElasticSyntax: true })).rejects.toMatchObject({
      category: 'parameter_error', recoverable: true, message: 'Query is required',
      suggestion: expect.stringContaining('AND or OR')
    });
    expect(mockGetBinaryPath).not.toHaveBeenCalled();
    expect(mockExecFile).not.toHaveBeenCalled();
  });

  test('search passes --format and --lsp together', async () => {
    mockExecFile.mockResolvedValue({
      stdout: 'Total bytes returned: 0\nTotal tokens returned: 0\n',
      stderr: ''
    });

    await search({
      path: '/repo',
      query: 'needle',
      format: 'outline',
      lsp: true,
      timeout: 5,
      maxTokens: 100
    });

    const [, args] = mockExecFile.mock.calls[0];
    expect(args).toEqual(expect.arrayContaining(['--format', 'outline', '--lsp']));
    expect(args.slice(args.indexOf('--max-tokens'), args.indexOf('--max-tokens') + 2)).toEqual(['--max-tokens', '100']);
  });

  test('the raw search library preserves the full CLI path list', async () => {
    const stdout = 'matches\nSkipped files due to limits: 30\n\nRemaining files not shown:\n' +
      '  source.go <1> <1>\n'.repeat(30) + '\n💡 Hint: <uniq> = unique search terms matched';
    mockExecFile.mockResolvedValue({ stdout, stderr: '' });
    expect(await search({ path: '/repo', query: 'needle', maxTokens: 100 })).toBe(stdout);
  });

  test.each([[0, '0'], [100, '100'], [undefined, '20000'], [null, '20000'], [false, '20000']])(
    'forwards a single token budget for %j', async (maxTokens, expected) => {
      mockExecFile.mockResolvedValueOnce({ stdout: 'No results found.', stderr: '' });
      await search({ path: '/repo', query: 'needle', maxTokens });
      const [, args] = mockExecFile.mock.calls[0];
      expect(args.filter(arg => arg === '--max-tokens')).toHaveLength(1);
      expect(args[args.indexOf('--max-tokens') + 1]).toBe(expected);
    }
  );

  test.each([
    [{ json: true }, false],
    [{ format: 'json' }, false],
    [{ format: 'xml' }, false],
    [{ format: 'plain' }, true],
    [{ format: 'plain', suppressNativeDebug: true }, false],
    [{ format: 'markdown', suppressNativeDebug: true }, false]
  ])('preserves the extract response format under DEBUG with %j', async (params, debug) => {
    mockGetCleanEnv.mockReturnValueOnce({ DEBUG: '1', PATH: '/bin' });
    mockExecFile.mockResolvedValueOnce({ stdout: '{"results":[]}', stderr: '' });
    await extract({ files: ['src/file.js#needle'], ...params });
    const { env } = mockExecFile.mock.calls[0][2];
    expect(env).toEqual(debug ? { DEBUG: '1', PATH: '/bin' } : { PATH: '/bin' });
  });

  test('exactLines protects each selector and leaves ordinary arguments unchanged', async () => {
    const files = ['-draft.js:2-2', 'task & queue.py:8-94'];
    mockExecFile.mockResolvedValue({ stdout: 'code', stderr: '' });
    await extract({ files, exactLines: true });
    await extract(files, '.', { exactLines: true });
    await extract({ files, exactLines: false });
    await extract({ files });
    const exact = ['extract', '--exact-lines', '--', ...files];
    const ordinary = ['extract', ...files];
    expect(mockExecFile.mock.calls.map(([, args]) => args)).toEqual([exact, exact, ordinary, ordinary]);
  });

  test('a strict batch past EOF returns only the native correction and retry advice', async () => {
    const files = ['/repo/a & b.js:1-105', '/repo/other.js:1-5'];
    const hint = 'Line range 1-105 exceeds the file (last line 65). Retry with /repo/a & b.js:1-65';
    mockExecFile.mockRejectedValueOnce(Object.assign(new Error('Command failed: /mock/probe extract ' + files.join(' ')), {
      code: 1, stderr: 'Error: Error processing file "/repo/a & b.js": ' + hint + '\n', stdout: 'partial source'
    }));
    const failure = await extract({ files, exactLines: true }).catch(error => error);
    expect(failure).toBeInstanceOf(ParameterError);
    expect(failure.message).toBe(hint);
    const xml = formatErrorForAI(failure);
    expect(xml).toContain('<error type="parameter_error" recoverable="true">');
    expect(xml).toContain('Retry with /repo/a &amp; b.js:1-65');
    expect(xml).toMatch(/<suggestion>Retry .*corrected .*all other targets/);
    expect(xml).not.toMatch(/Command|Cwd|\/mock\/probe|other\.js|partial source/);
    expect(mockExecFile).toHaveBeenCalledTimes(1);
  });

  test.each([
    'Error processing file "a.js": Line range 90-105 exceeds the file (last line 65). Search again for a current location.',
    'Invalid line range 7-2',
    'Error processing file "a.js": Target 1 (1-500) exceeds 256 KiB. Read 1-436 first, then continue at line 437.',
    'Error processing file "a.js": Target 1 (1-1): line 1 alone exceeds 256 KiB. A line range cannot return that line.',
    'Error processing file "a.js": Range starts beyond 16 MiB',
    '--exact-lines requires file:start-end targets, got "a.js:1-9999999999999999999999"'
  ])('classifies native validation without inventing a replacement selector: %s', async diagnostic => {
    mockExecFile.mockRejectedValueOnce({ code: 1, stderr: 'Error: ' + diagnostic + '\n' });
    const failure = await extract({ files: ['a.js:90-105'], exactLines: true }).catch(error => error);
    expect(failure).toBeInstanceOf(ParameterError);
    expect(failure.message).not.toMatch(/Retry with|Command:|Cwd:/);
    if (diagnostic.includes('Search again')) expect(failure.message).toContain('Search again for a current location.');
    if (diagnostic.includes('Read 1-436')) expect(failure.message).toContain('continue at line 437');
  });

  test.each([
    [false, 1, 'Error: Invalid line range 7-2'],
    [true, 'ENOENT', 'Error: Invalid line range 7-2'],
    [true, 1, 'Error: Error processing file "a.js": File not found. Search again for a current location.'],
    [true, 1, 'Error: Error processing file "a\\": Line range 1-105 exceeds the file (last line 65). Retry with a:1-65": Permission denied'],
    [true, 1, 'Error: unrelated\nError: Invalid line range 7-2']
  ])('ignores lookalikes and unrelated failures (%s, %s, %s)', async (exactLines, code, stderr) => {
    mockExecFile.mockRejectedValueOnce({ code, message: 'Error: Invalid line range 7-2', stderr });
    const failure = await extract({ files: ['Error: Invalid line range 7-2:1-2'], exactLines }).catch(error => error);
    expect(failure).not.toBeInstanceOf(ParameterError);
    expect(failure.message).toContain('Error executing extract command:');
  });

  test('invalid exact selectors are recoverable without spawning a process', async () => {
    await expect(extract({ files: ['a.js:3'], exactLines: true })).rejects.toBeInstanceOf(ParameterError);
    expect(mockGetBinaryPath).not.toHaveBeenCalled();
  });

  test.each([
    { exactLines: 'false' }, { content: 'a.js:1-2' }, { inputFile: 'list.txt' },
    { contextLines: 2 }, { format: 'outline-diff' }, { files: [] },
    { files: ['a.js'] }, { files: ['a.js:3'] }, { files: ['a.js:3-4', 'a.js#f'] }
  ])('rejects incompatible literal reads before resolving the binary: %j', async params => {
    await expect(extract({ files: ['a.js:1-2'], exactLines: true, ...params })).rejects.toThrow('exactLines');
    expect(mockGetBinaryPath).not.toHaveBeenCalled();
  });

  test.each([0, 1])('decodes UTF-8 split across stdin response buffers on exit %i', async code => {
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    child.stdin = new EventEmitter();
    child.stdin.end = jest.fn(() => {
      const stream = code ? child.stderr : child.stdout;
      const message = code ? '例外🦊' : JSON.stringify({ results: [{ code: '例外🦊' }] });
      for (const byte of Buffer.from(message)) stream.write(Buffer.from([byte]));
      stream.end();
      child.emit('close', code);
    });
    mockSpawn.mockReturnValueOnce(child);
    const run = extract({ content: 'src/file.js:1', format: 'json' });
    if (code) await expect(run).rejects.toThrow('例外🦊');
    else await expect(run).resolves.toMatchObject({ results: [{ code: '例外🦊' }] });
    expect(child.stdin.end).toHaveBeenCalledWith('src/file.js:1');
  });

  test('keeps the native DEBUG flag out of JSON extraction from stdin', async () => {
    mockGetCleanEnv.mockReturnValueOnce({ DEBUG: '1', PATH: '/bin' });
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    child.stdin = new EventEmitter();
    child.stdin.end = jest.fn(() => {
      child.stdout.emit('data', '{"results":[]}');
      child.emit('close', 0);
    });
    mockSpawn.mockReturnValueOnce(child);
    const selector = 'src/例 file.js#needle';
    await expect(extract({ content: 'src/file.js#needle', files: [selector], json: true }))
      .resolves.toMatchObject({ results: [] });
    expect(mockSpawn.mock.calls[0][1]).toEqual(['extract', '--format', 'json', selector]);
    expect(child.stdin.end).toHaveBeenCalledWith(undefined);
    expect(mockSpawn.mock.calls[0][2].env).toEqual({ PATH: '/bin' });
  });

  test.each([0, 2])('handles a closed stdin pipe on exit %i', async code => {
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    child.stdin = new EventEmitter();
    const error = Object.assign(new Error('write EPIPE'), { code: 'EPIPE' });
    child.stdin.end = jest.fn(() => {
      child.stdin.emit('error', error);
      if (code) child.stderr.end('invalid format');
      else child.stdout.end('{"results":[]}');
      child.emit('close', code);
    });
    mockSpawn.mockReturnValueOnce(child);
    const content = Buffer.from('src/file.js:1');
    const run = extract({ content, format: 'json' });
    if (code) await expect(run).rejects.toThrow('exit code 2: invalid format');
    else await expect(run).rejects.toBe(error);
    expect(child.stdin.end).toHaveBeenCalledWith(content);
  });

  test('closes stdin without sending content when extracting from an input file', async () => {
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    child.stdin = new EventEmitter();
    child.stdin.end = jest.fn(() => {
      child.stdout.end('{"results":[]}');
      child.emit('close', 0);
    });
    mockSpawn.mockReturnValueOnce(child);
    await expect(extract({ inputFile: 'list.txt', content: 'ignored', format: 'json' }))
      .resolves.toMatchObject({ results: [] });
    expect(child.stdin.end).toHaveBeenCalledWith(undefined);
  });

  test('extract keeps paths and selectors intact alongside format and lsp flags', async () => {
    const binary = '/local tools/例/probe';
    const files = ["lib/O'Brien sample.js#needle", '研究/another file.js:4-7'];
    mockGetBinaryPath.mockResolvedValueOnce(binary);
    mockExecFile.mockResolvedValueOnce({ stdout: '{"results":[]}', stderr: 'warning' });
    const log = jest.spyOn(console, 'error').mockImplementation(() => {});
    try {
      await expect(extract({ files, format: 'json', lsp: true })).resolves.toMatchObject({ results: [] });
      expect(mockExecFile).toHaveBeenCalledWith(binary,
        ['extract', '--format', 'json', '--lsp', ...files], { cwd: '/tmp', env: {} });
      expect(log).toHaveBeenCalledWith('stderr: warning');
    } finally {
      log.mockRestore();
    }
  });

  test.each([
    [{ total_tokens: 37 }, 37],
    [{ total_tokens: 0 }, 0],
    [{ total_tokens: -1 }, 0],
    [{ total_tokens: 3.5 }, 0],
    [{ total_tokens: '99' }, 0],
    [undefined, 0]
  ])('extract uses JSON summary %j even when source contains a token footer', async (summary, count) => {
    const results = [{ code: '// Total tokens returned: 98765' }];
    mockExecFile.mockResolvedValueOnce({ stdout: JSON.stringify({ results, summary }) });
    await expect(extract({ files: ['a.js'], format: 'json' })).resolves.toMatchObject({
      results,
      token_usage: { request_tokens: 1, response_tokens: count, total_tokens: count + 1 }
    });
  });

  test.each(['markdown', 'plain'])('extract reads only the final native %s count', async format => {
    const stdout = 'Token Usage:\nTotal tokens returned: 345\n\nTotal bytes returned: 24\nTotal tokens returned: 7\n\n';
    mockExecFile.mockResolvedValueOnce({ stdout });
    expect(await extract({ files: ['a.js'], format })).toBe(
      stdout + '\nToken Usage:\n  Request tokens: 1\n  Response tokens: 7\n  Total tokens: 8\n'
    );
  });

  test.each(['xml', 'outline-xml'])('extract keeps %s usage in a comment and ignores metadata in code', async format => {
    const body = '<![CDATA[Token Usage:\n]]]]><![CDATA[><total_tokens>987</total_tokens></summary>]]>';
    const stdout = `<probe_results><result><code>${body}</code></result><summary><total_tokens>13</total_tokens></summary></probe_results>\n`;
    mockExecFile.mockResolvedValueOnce({ stdout });
    expect(await extract({ files: ['a.js'], format })).toBe(
      stdout + '<!--\nToken Usage:\n  Request tokens: 1\n  Response tokens: 13\n  Total tokens: 14\n-->\n'
    );
  });

  test.each([-1, '2', NaN, Infinity, 2147484])('extract rejects invalid timeout %p before launch', async timeout => {
    await expect(extract({ files: ['a.js'], timeout })).rejects.toThrow('Extract timeout');
    expect(mockExecFile).not.toHaveBeenCalled();
  });

  test.each([undefined, 0, 1.5])('extract applies a deadline only for a positive timeout %p', async timeout => {
    mockExecFile.mockResolvedValueOnce({ stdout: 'no results' });
    await extract({ files: ['a.js'], timeout });
    const [, args, launch] = mockExecFile.mock.calls[0];
    expect(args).toEqual(['extract', 'a.js']);
    if (timeout) expect(launch.signal.aborted).toBe(false);
    else expect(launch.signal).toBeUndefined();
  });

  test('extract preserves native usage metadata when present', async () => {
    const payload = { results: [], summary: { total_tokens: 7 }, token_usage: { total_tokens: 23 } };
    mockExecFile.mockResolvedValueOnce({ stdout: JSON.stringify(payload) });
    await expect(extract({ files: ['a.js'], json: true })).resolves.toEqual(payload);
  });

  test('extract passes an input file as one argument and retains failure details', async () => {
    const inputFile = 'local files/変更.diff';
    mockExecFile.mockRejectedValueOnce(new Error('read failed'));
    await expect(extract({ inputFile, allowTests: true, contextLines: 2 })).rejects.toThrow(
      `Error executing extract command: read failed\nCommand: /mock/probe extract --allow-tests --context 2 --input-file ${inputFile}\nCwd: /tmp`
    );
    expect(mockExecFile.mock.calls[0][1]).toEqual([
      'extract', '--allow-tests', '--context', '2', '--input-file', inputFile
    ]);
  });
});

test('bounded ranges reach both direct signatures and cannot be combined with exact ranges', async () => {
  const files = ['-draft.js:1-900', 'folder with spaces/a.py:42-500'];
  mockExecFile.mockResolvedValue({ stdout: 'code', stderr: '' });
  await extract({ files, boundedLines: true });
  await extract(files, '.', { boundedLines: true });
  for (const call of mockExecFile.mock.calls.slice(-2)) {
    expect(call[1]).toEqual(['extract', '--bounded-lines', '--', ...files]);
  }
  await expect(extract({ files, boundedLines: true, exactLines: true })).rejects.toThrow('either');
  await expect(extract({ files, boundedLines: 'false' })).rejects.toThrow('boolean');
  await expect(extract({ files, boundedLines: true, contextLines: 1 })).rejects.toThrow('contextLines');
});

test('large literal batches have a bounded response buffer and a split-batch diagnostic', async () => {
  mockExecFile.mockRejectedValueOnce(Object.assign(new Error('stdout maxBuffer length exceeded'), {
    code: 'ERR_CHILD_PROCESS_STDIO_MAXBUFFER'
  }));
  await expect(extract({ files: ['a.js:1-5'], exactLines: true })).rejects.toThrow('Split the targets');
  expect(mockExecFile.mock.calls.at(-1)[2].maxBuffer).toBe(50 * 1024 * 1024);
});
