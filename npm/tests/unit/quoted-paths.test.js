/**
 * Tests for quoted path handling in parseTargets, splitQuotedString, and parseAndResolvePaths.
 *
 * File paths with spaces must be quoted (single or double) to be treated as
 * a single target. See: https://github.com/probelabs/probe/issues/519
 */

import path from 'path';
import { parseTargets, splitQuotedString, parseAndResolvePaths, parseSearchRoots } from '../../src/tools/common.js';

const resolve = (...args) => path.resolve(...args);

describe('splitQuotedString', () => {
	test('splits simple space-separated tokens', () => {
		expect(splitQuotedString('a b c')).toEqual(['a', 'b', 'c']);
	});

	test('splits comma-separated tokens', () => {
		expect(splitQuotedString('a,b,c')).toEqual(['a', 'b', 'c']);
	});

	test('splits mixed comma and space-separated tokens', () => {
		expect(splitQuotedString('a, b c')).toEqual(['a', 'b', 'c']);
	});

	test('preserves double-quoted strings with spaces', () => {
		expect(splitQuotedString('"path with spaces/file.md" other.rs'))
			.toEqual(['path with spaces/file.md', 'other.rs']);
	});

	test('preserves single-quoted strings with spaces', () => {
		expect(splitQuotedString("'path with spaces/file.md' other.rs"))
			.toEqual(['path with spaces/file.md', 'other.rs']);
	});

	test('handles escaped characters in quotes', () => {
		expect(splitQuotedString('"path\\"with\\"quotes" other'))
			.toEqual(['path"with"quotes', 'other']);
	});

	test('handles multiple quoted strings', () => {
		expect(splitQuotedString('"first path/a.md" "second path/b.md"'))
			.toEqual(['first path/a.md', 'second path/b.md']);
	});

	test('handles mixed quoted and unquoted', () => {
		expect(splitQuotedString('plain.rs "path with spaces/file.md" another.js'))
			.toEqual(['plain.rs', 'path with spaces/file.md', 'another.js']);
	});

	test('handles empty string', () => {
		expect(splitQuotedString('')).toEqual([]);
	});

	test('handles only whitespace', () => {
		expect(splitQuotedString('   ')).toEqual([]);
	});

	test('handles quoted string with commas inside', () => {
		expect(splitQuotedString('"file,with,commas.md" other.rs'))
			.toEqual(['file,with,commas.md', 'other.rs']);
	});
});

describe('parseTargets with quoted paths', () => {
	test('preserves quoted path with spaces (issue #519)', () => {
		const result = parseTargets('"Customers/First American/drive/First American Meeting Notes.md"');
		expect(result).toEqual(['Customers/First American/drive/First American Meeting Notes.md']);
	});

	test('handles quoted path alongside unquoted targets', () => {
		const result = parseTargets('"Customers/First American/Meeting Notes.md" other.rs:10-20');
		expect(result).toEqual(['Customers/First American/Meeting Notes.md', 'other.rs:10-20']);
	});

	test('handles quoted path with symbol suffix outside quotes', () => {
		const result = parseTargets('"path with spaces/file.rs"#MySymbol');
		expect(result).toEqual(['path with spaces/file.rs#MySymbol']);
	});

	test('still works for simple unquoted targets', () => {
		expect(parseTargets('file1.rs:10 file2.rs:20'))
			.toEqual(['file1.rs:10', 'file2.rs:20']);
	});

	test('still works for comma-separated targets', () => {
		expect(parseTargets('file1.rs, file2.rs'))
			.toEqual(['file1.rs', 'file2.rs']);
	});
});

describe('parseAndResolvePaths with quoted paths', () => {
	test('preserves quoted path with spaces', () => {
		const result = parseAndResolvePaths('"Customers/First American/Notes.md"', '/workspace');
		expect(result).toEqual([resolve('/workspace', 'Customers/First American/Notes.md')]);
	});

	test('handles quoted path alongside unquoted paths', () => {
		const result = parseAndResolvePaths('"path with spaces/a.md", src/b.rs', '/workspace');
		expect(result).toEqual([
			resolve('/workspace', 'path with spaces/a.md'),
			resolve('/workspace', 'src/b.rs'),
		]);
	});

	test('handles quoted absolute path with spaces', () => {
		const result = parseAndResolvePaths('"/home/user/My Documents/file.md"', '/workspace');
		expect(result).toEqual(['/home/user/My Documents/file.md']);
	});

	test('still splits unquoted space-separated paths that look like files', () => {
		const result = parseAndResolvePaths('src/ranking.rs src/simd_ranking.rs', '/workspace');
		expect(result).toEqual([
			resolve('/workspace', 'src/ranking.rs'),
			resolve('/workspace', 'src/simd_ranking.rs'),
		]);
	});

	test('still does not split unquoted paths that do not look like files', () => {
		const result = parseAndResolvePaths('some random text', '/workspace');
		expect(result).toEqual([resolve('/workspace', 'some random text')]);
	});
});

describe('explicit search roots', () => {
	test('keeps dependencies and resolves a relative working directory once', () => {
		const cwd = 'subproject';
		expect(parseSearchRoots(undefined, cwd)).toEqual([resolve(cwd)]);
		expect(parseSearchRoots('go:example.com/mod, js:pkg, rust:util, my app/src', cwd)).toEqual([
			'go:example.com/mod', 'js:pkg', 'rust:util', resolve(cwd, 'my app/src')
		]);
	});

	test('keeps quoted spaces, commas, Windows separators, and internal apostrophes', () => {
		const roots = [' app ', 'C:\\a,b\\', 'C:\\source\\file.go', '\\\\server\\share\\logs'];
		const input = roots.map(root => '"' + root + '"').join(', ') + ", user's app";
		expect(parseSearchRoots(input)).toEqual([...roots, "user's app"]);
	});

	test.each(['', '  ', ',a', 'a,', 'a,,b', 'a, ""', '"a" "b"', "'a", '"a"b'])(
		'rejects malformed lists without dropping entries: %s',
		input => expect(() => parseSearchRoots(input)).toThrow('comma-separated paths')
	);
});

describe('literal range targets', () => {
	test('preserves path characters and accepts the range inside or after quotes', () => {
		const win = 'C:\\Work Files\\src\\lib.rs:12-14';
		expect(parseTargets('"' + win + '" ' + "s'rc/main.rs:1-1, " + '"a,b.ts":2-3', true))
			.toEqual([win, "s'rc/main.rs:1-1", 'a,b.ts:2-3']);
	});

	test.each(['a:1-2 ""', 'a:1-2,', 'a:1-2,,b:2-2', '"a:1-2', '"a"b:1-2', '"":2-3'])(
		'rejects the entire malformed request: %s',
		input => expect(() => parseTargets(input, true)).toThrow('file:start-end')
	);
});

describe('ordinary extract target names', () => {
	test('preserves backslashes, apostrophes and escaped quotes without changing the selector', () => {
		const file = "C:\\Work Files\\user's project\\lib.rs";
		expect(parseTargets('"' + file + '"#run ' + "user's.js:20")).toEqual([file + '#run', "user's.js:20"]);
		expect(parseTargets('"a\\"b":1')).toEqual(['a"b:1']);
	});

	test('preserves a quoted component in an ordinary path', () => {
		expect(parseTargets(`edge/"region, one/client's policy.py":4-4`)).toEqual(["edge/region, one/client's policy.py:4-4"]);
		expect(parseTargets("src/'file name.rs'#run")).toEqual(['src/file name.rs#run']);
	});

	test('rejects an empty or unclosed path before attempting an unrelated file', () => {
		expect(() => parseTargets('other.ts:1 ""')).toThrow('Empty quoted');
		expect(() => parseTargets('"other.ts:1-2')).toThrow('Unclosed quote');
	});
});

test('partial quotes cannot silently split one path into two roots or two ranges', () => {
	expect(() => parseSearchRoots('src/"a,b"')).toThrow('entire path');
	expect(() => parseSearchRoots("src/'a,b'")).toThrow('entire path');
	expect(() => parseTargets('src/"a:1-2 b":3-4', true)).toThrow('file:start-end');
	expect(() => parseSearchRoots(null)).toThrow('comma-separated paths');
});

describe('query and delegated search paths', () => {
	test('keeps separators and apostrophes in mixed quoted and plain names', () => {
		const first = "D:\\Work Files\\client's files\\index.ts";
		expect(parseAndResolvePaths("owner's/docs, \"" + first + '"')).toEqual(["owner's/docs", first]);
		expect(parseAndResolvePaths("owner's folder/docs")).toEqual(["owner's folder/docs"]);
	});

	test('allows a quoted path ending in a backslash', () => {
		if (path.sep === '\\') {
			expect(parseAndResolvePaths('"D:\\", "\\\\server\\shared files\\"'))
				.toEqual(['D:\\', '\\\\server\\shared files\\']);
		} else {
			expect(parseTargets('"file\\\\":1-5')).toEqual(['file\\:1-5']);
			expect(parseTargets('"a\\\\b.ts":1-5')).toEqual(['a\\b.ts:1-5']);
			expect(parseAndResolvePaths('"foo\\\\"')).toEqual(['foo\\']);
		}
	});

	test('keeps escaped apostrophes at the end of a name or before a comma', () => {
		expect(parseAndResolvePaths("'authors\\''")).toEqual(["authors'"]);
		expect(parseAndResolvePaths("'a\\',b.ts'")).toEqual(["a',b.ts"]);
	});

	test('still accepts escaped quotes and rejects a broken list', () => {
		expect(parseAndResolvePaths('"a\\"b.ts"')).toEqual(['a"b.ts']);
		expect(() => parseAndResolvePaths('a, "broken')).toThrow('Unclosed quote');
		expect(() => parseAndResolvePaths('""')).toThrow('Empty quoted');
	});

	test('an escaped apostrophe before a space stays inside one path', () => {
		const input = "'D:\\work\\authors\\' logs\\file.ts'";
		const expected = "D:\\work\\authors' logs\\file.ts";
		expect(parseAndResolvePaths(input)).toEqual([expected]);
		expect(parseTargets(input + ':4-5')).toEqual([expected + ':4-5']);
	});
});
