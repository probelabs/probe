// Compile against the public package declarations, including the positional API.
import { search, query, extract } from '@probelabs/probe';

const text: string[] = await Promise.all([
  search('check', '.', { maxResults: 1 }),
  query('check', undefined, { language: 'typescript' }),
  extract(['src/check.ts:1']),
  extract({ cwd: '.', files: ['src/check.ts:1'], format: 'plain' })
]);
for (const page of await Promise.all([
  search({ query: 'check', path: '.', format: 'json', session: 'new' }),
  query({ pattern: 'check', path: '.', json: true }),
  extract(['src/check.ts:1'], '.', { format: 'json' }),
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
