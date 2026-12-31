import assert from 'node:assert/strict';
import test from 'node:test';
import { formatCapabilities, formatListTruncation, UNKNOWN } from '../src/api/formatters';

test('BL-0083: a capped backlog list says how many of the total are shown', () => {
  assert.equal(formatListTruncation(20, 57), 'Showing 20 of 57');
  assert.equal(formatListTruncation(20, 20), null);
  assert.equal(formatListTruncation(0, 0), null);
  assert.equal(formatListTruncation(20, null), null);
  for (const shown of [NaN, Infinity, -5]) assert.equal(formatListTruncation(shown, 57), null);
});

test('BL-0087: empty capabilities are distinct from unknown capabilities', () => {
  assert.equal(formatCapabilities([]), 'None');
  assert.equal(formatCapabilities(null), UNKNOWN);
  assert.equal(formatCapabilities(undefined), UNKNOWN);
  assert.equal(formatCapabilities(['provider:codex', 'gpu']), 'provider:codex, gpu');
});
