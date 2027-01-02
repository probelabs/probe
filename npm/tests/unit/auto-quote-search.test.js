/**
 * Tests for autoQuoteSearchTerms — auto-quoting mixed-case and underscore terms
 * to prevent unwanted stemming/splitting in search queries.
 */

import { autoQuoteSearchTerms } from '../../src/tools/searchTerms.js';

describe('question and operator handling', () => {
	test.each([
		'How does getUserData handle an empty user_id?',
		'When does readFrame clear the cache',
		'Can “file” use a named SQLAdapter?',
		'Where does the "AND OR" clause enter readFrame?',
		'In a worker, how is the request_id chosen? Show callers.',
	])('preserves question text for the CLI: %s', text => {
		expect(autoQuoteSearchTerms(text)).toBe(text);
	});

	test.each([
		['what readFrame', 'what "readFrame"'],
		['where readFrame OR writeFrame', 'where "readFrame" OR "writeFrame"'],
		['how readFrame path:src', 'how "readFrame" path:src'],
	])('preserves keyword behavior: %s', (text, expected) => {
		expect(autoQuoteSearchTerms(text)).toBe(expected);
	});
});

describe('autoQuoteSearchTerms', () => {
	test('should quote camelCase terms', () => {
		expect(autoQuoteSearchTerms('limitDRL')).toBe('"limitDRL"');
		expect(autoQuoteSearchTerms('getUserData')).toBe('"getUserData"');
		expect(autoQuoteSearchTerms('ForwardMessage')).toBe('"ForwardMessage"');
	});

	test('should quote PascalCase terms with case transitions', () => {
		expect(autoQuoteSearchTerms('ThrottleRetryLimit')).toBe('"ThrottleRetryLimit"');
		expect(autoQuoteSearchTerms('SessionLimiter')).toBe('"SessionLimiter"');
	});

	test('should NOT quote simple capitalized words (no case transition)', () => {
		expect(autoQuoteSearchTerms('Redis')).toBe('Redis');
		expect(autoQuoteSearchTerms('Limiter')).toBe('Limiter');
		expect(autoQuoteSearchTerms('Handler')).toBe('Handler');
		expect(autoQuoteSearchTerms('rate limit middleware Redis')).toBe('rate limit middleware Redis');
	});

	test('should quote underscore terms', () => {
		expect(autoQuoteSearchTerms('allowed_ips')).toBe('"allowed_ips"');
		expect(autoQuoteSearchTerms('rate_limit')).toBe('"rate_limit"');
		expect(autoQuoteSearchTerms('MAX_RETRY_COUNT')).toBe('"MAX_RETRY_COUNT"');
	});

	test('should not quote all-lowercase terms', () => {
		expect(autoQuoteSearchTerms('rate limit')).toBe('rate limit');
		expect(autoQuoteSearchTerms('middleware')).toBe('middleware');
	});

	test('should not quote all-uppercase terms (likely acronyms)', () => {
		expect(autoQuoteSearchTerms('CIDR')).toBe('CIDR');
		expect(autoQuoteSearchTerms('API')).toBe('API');
	});

	test('should preserve already-quoted terms', () => {
		expect(autoQuoteSearchTerms('"limitDRL"')).toBe('"limitDRL"');
		expect(autoQuoteSearchTerms('"already quoted"')).toBe('"already quoted"');
	});

	test('should preserve boolean operators', () => {
		expect(autoQuoteSearchTerms('rate AND limit')).toBe('rate AND limit');
		expect(autoQuoteSearchTerms('foo OR bar')).toBe('foo OR bar');
		expect(autoQuoteSearchTerms('NOT deprecated')).toBe('NOT deprecated');
	});

	test('should handle mixed quoted and unquoted terms', () => {
		expect(autoQuoteSearchTerms('"limitDRL" limitRedis')).toBe('"limitDRL" "limitRedis"');
		expect(autoQuoteSearchTerms('rate "getUserData"')).toBe('rate "getUserData"');
	});

	test('should handle multiple camelCase terms with OR', () => {
		expect(autoQuoteSearchTerms('limitDRL limitRedis')).toBe('"limitDRL" "limitRedis"');
		expect(autoQuoteSearchTerms('ForwardMessage SessionLimiter')).toBe('"ForwardMessage" "SessionLimiter"');
	});

	test('should handle mixed camelCase and plain terms', () => {
		expect(autoQuoteSearchTerms('rate ThrottleRetryLimit')).toBe('rate "ThrottleRetryLimit"');
		expect(autoQuoteSearchTerms('middleware ForwardMessage handler')).toBe('middleware "ForwardMessage" handler');
	});

	test('should handle camelCase with AND operator', () => {
		expect(autoQuoteSearchTerms('SessionLimiter AND ForwardMessage')).toBe('"SessionLimiter" AND "ForwardMessage"');
	});

	test('should handle empty and null inputs', () => {
		expect(autoQuoteSearchTerms('')).toBe('');
		expect(autoQuoteSearchTerms(null)).toBe(null);
		expect(autoQuoteSearchTerms(undefined)).toBe(undefined);
	});

	test('should not double-quote terms that are already properly quoted', () => {
		expect(autoQuoteSearchTerms('"ForwardMessage" "SessionLimiter"')).toBe('"ForwardMessage" "SessionLimiter"');
	});
});
