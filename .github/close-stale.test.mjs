// node --test .github/close-stale.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';
import { CLOSED_NO_INFO, CLOSED_TESTED, verdict } from './close-stale.mjs';

const NOW = Date.parse('2026-12-20T12:00:00Z');
const daysAgo = (days) => new Date(NOW - days * 24 * 60 * 60 * 1000).toISOString();

const issue = (...labels) => ({ number: 1, title: 't', locked: false, labels: labels.map((name) => ({ name })) });
const notice = (days) => ({
  user: { login: 'github-actions[bot]', type: 'Bot' },
  author_association: 'NONE',
  created_at: daysAgo(days),
  body: 'The fix is out in Arke 0.12.2.\n<!-- release-notice:stable -->',
});
const preview = (days) => ({ ...notice(days), body: 'The fix is in the preview.\n<!-- release-notice:preview -->' });
const owner = (days) => ({ user: { login: 'o', type: 'User' }, author_association: 'OWNER', created_at: daysAgo(days), body: 'Which version?' });
const reporter = (days) => ({ user: { login: 'r', type: 'User' }, author_association: 'NONE', created_at: daysAgo(days), body: 'still here' });

test('a fix out for a week with nothing said since is closed as completed', () => {
  assert.deepEqual(verdict(issue('bug', 'needs testing'), [reporter(30), notice(8)], NOW), {
    reason: 'completed',
    body: CLOSED_TESTED,
  });
});

test('a fix out for less than a week stays open', () => {
  assert.equal(verdict(issue('needs testing'), [notice(6)], NOW), null);
});

test('only the stable notice counts, not the preview one', () => {
  assert.equal(verdict(issue('needs testing'), [preview(20)], NOW), null);
  assert.equal(verdict(issue('needs testing'), [], NOW), null);
});

test('anybody writing after the notice keeps it open', () => {
  assert.equal(verdict(issue('needs testing'), [notice(20), reporter(19)], NOW), null);
  const other = { ...reporter(19), user: { login: 'someone-else', type: 'User' } };
  assert.equal(verdict(issue('needs testing'), [notice(20), other], NOW), null);
});

test('a later notice counts from itself', () => {
  assert.equal(verdict(issue('needs testing'), [notice(30), reporter(20), notice(3)], NOW), null);
  assert.equal(verdict(issue('needs testing'), [notice(30), reporter(20), notice(9)], NOW)?.reason, 'completed');
});

test('the maintainer writing after the notice starts the week over', () => {
  assert.equal(verdict(issue('needs testing'), [notice(20), owner(5)], NOW), null);
  assert.equal(verdict(issue('needs testing'), [notice(20), owner(8)], NOW)?.reason, 'completed');
});

test('a question unanswered for two weeks is closed as not planned', () => {
  assert.deepEqual(verdict(issue('bug', 'needs info'), [reporter(40), owner(15)], NOW), {
    reason: 'not_planned',
    body: CLOSED_NO_INFO,
  });
  assert.equal(verdict(issue('needs info'), [owner(13)], NOW), null);
});

test('an answer to the question keeps it open', () => {
  assert.equal(verdict(issue('needs info'), [owner(30), reporter(29)], NOW), null);
});

test('a bot comment after the question does not count as an answer', () => {
  assert.equal(verdict(issue('needs info'), [owner(30), notice(29)], NOW)?.reason, 'not_planned');
});

test('needs info without a maintainer comment, or on a planned feature, stays open', () => {
  assert.equal(verdict(issue('needs info'), [reporter(40)], NOW), null);
  assert.equal(verdict(issue('needs info', 'planned'), [owner(40)], NOW), null);
});

test('issues without either label, locked ones and pull requests are left alone', () => {
  assert.equal(verdict(issue('bug'), [notice(40)], NOW), null);
  assert.equal(verdict({ ...issue('needs testing'), locked: true }, [notice(40)], NOW), null);
  assert.equal(verdict({ ...issue('needs testing'), pull_request: {} }, [notice(40)], NOW), null);
});

test('labels given as plain names work too', () => {
  assert.equal(verdict({ ...issue(), labels: ['needs testing'] }, [notice(8)], NOW)?.reason, 'completed');
});
