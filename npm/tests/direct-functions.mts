// Compile against the public package declarations, including the positional API.
import { search, query, extract, extractTool, type DirectSearchOptions } from '@probelabs/probe';

// Existing consumers can read the single path as a string.
const checkSingle = (input: DirectSearchOptions): string => input.path;
const multi: DirectSearchOptions<readonly string[]> = { query: 'check', path: ['src', 'other src'] };

const text: string[] = await Promise.all([
  search('check', '.', { maxResults: 1 }),
  search({ query: 'check', path: ['src', 'other src'] as const }),
  query('check', undefined, { language: 'typescript' }),
  extract(['src/check.ts:1']),
  extract(['src/check.ts:1-2'], '.', { exactLines: true }),
  extract({ files: ['src/check.ts:1-2'], exactLines: true }),
  extractTool({ cwd: '.' }).execute({ targets: 'src/check.ts:1-2', exact_lines: true }),
  extract({ cwd: '.', files: ['src/check.ts:1'], format: 'plain' })
]);
for (const page of await Promise.all([
  search({ query: 'check', path: '.', format: 'json', session: 'new' }),
  search({ ...multi, format: 'json', session: 'new' }),
  query({ pattern: 'check', path: '.', json: true }),
  extract(['src/check.ts:1'], '.', { format: 'json' }),
  extract(['src/check.ts:1-2'], '.', { format: 'json', exactLines: true, contextLines: 0 }),
  extract({ files: ['src/check.ts:1-2'], format: 'json', exactLines: true }),
  extract({ content: 'src/check.ts:1', json: true })
])) {
  if (typeof page !== 'string') text.push(page.results[0].file);
}
// @ts-expect-error The object form requires a path.
search({ query: 'check' });
// @ts-expect-error Extraction requires selectors or input.
extract({ cwd: '.' });
// @ts-expect-error A scalar path is not a selector list.
extract('src/check.ts');

// @ts-expect-error Literal ranges need explicit files.
extract({ exactLines: true, content: 'a.js:1-2' });
// @ts-expect-error Literal ranges cannot include additional context.
extract(['src/check.ts:1-2'], '.', { exactLines: true, contextLines: 2 });
// @ts-expect-error A literal request cannot be a diff.
extract({ files: ['src/check.ts:1-2'], exactLines: true, format: 'outline-diff' });
// @ts-expect-error A list file is incompatible with exactLines.
extract({ inputFile: 'list.txt', exactLines: true });

extract(['src/check.ts:1-900'], '.', { boundedLines: true });
extract({ files: ['src/check.ts:1-900'], boundedLines: true, contextLines: 0 });
extractTool().execute({ targets: 'src/check.ts:1-900', bounded_lines: true });
// @ts-expect-error Literal modes are mutually exclusive.
extract({ files: ['a.js:1-2'], exactLines: true, boundedLines: true });
// @ts-expect-error A bounded read needs explicit selectors.
extract({ boundedLines: true, content: 'a.js:1-2' });
// @ts-expect-error The agent tool also accepts at most one literal mode.
extractTool().execute({ targets: 'src/check.ts:1-900', exact_lines: true, bounded_lines: true });
