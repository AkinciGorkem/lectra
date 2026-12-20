import assert from 'node:assert/strict';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { createContext, Script } from 'node:vm';
import { isMainThread, parentPort, Worker } from 'node:worker_threads';

const pairingToken = '0123456789abcdef';

async function runWorkerFixture() {
  let listener;
  let requests;
  globalThis.chrome = {
    storage: {
      local: { get: async (key) => key === 'lectra_pairing_token' ? { [key]: pairingToken } : {} },
    },
    runtime: { onMessage: { addListener: (handler) => { listener = handler; } } },
  };
  globalThis.fetch = async (url, { method, headers, body }) => {
    requests.push({ url, method, headers, body });
    return Response.json({});
  };

  // Import the shipped ES module unchanged in its own worker global scope.
  await import('../browser-extension/background.js');
  parentPort.on('message', (message) => {
    requests = [];
    let replied = false;
    const keepChannelOpen = listener(message, {}, (result) => {
      replied = true;
      parentPort.postMessage({ result, requests });
    });
    assert.ok(replied || keepChannelOpen === true, 'worker closed the reply channel before responding');
  });
}

function compileScript(name) {
  const file = new URL(`../browser-extension/${name}`, import.meta.url);
  return new Script(readFileSync(file, 'utf8'), { filename: file.href });
}

function pageContext(helper, content, url) {
  let listener;
  let response;
  const context = createContext({
    URL,
    window: { location: new URL(url) },
    document: { title: 'Document title | Udemy', querySelector: () => ({ textContent: ' Page heading ' }) },
    chrome: { runtime: { onMessage: { addListener: (handler) => { listener = handler; } } } },
  });
  helper.runInContext(context);
  content.runInContext(context);
  listener({ type: 'GET_PAGE_CONTEXT' }, {}, (value) => { response = value; });
  return response;
}

async function openPopup(helper, popup, url, contentReply) {
  const elements = new Map();
  const listeners = new Map();
  const messages = [];
  const context = createContext({
    URL,
    document: {
      getElementById(id) {
        const classes = new Set();
        const element = {
          classList: { add: (token) => classes.add(token), remove: (token) => classes.delete(token) },
          addEventListener: (event, handler) => listeners.set(`${id}:${event}`, handler),
        };
        elements.set(id, element);
        return element;
      },
    },
    chrome: {
      tabs: {
        query: async () => [{ id: 7, url, title: 'Active tab | Udemy' }],
        async sendMessage(id, { type }) {
          assert.equal(id, 7);
          assert.equal(type, 'GET_PAGE_CONTEXT');
          if (!contentReply) throw new Error('Receiving end does not exist.');
          return contentReply;
        },
      },
      runtime: {
        async sendMessage(message) {
          if (message.type === 'GET_PAIRING_STATE') return { hasToken: true, connected: true };
          assert.equal(message.type, 'HANDOFF_COURSE');
          messages.push({ ...message });
          return { ok: true };
        },
      },
    },
  });
  helper.runInContext(context);
  popup.runInContext(context);
  // Both startup tasks depend solely on already-settled fixture promises.
  await setImmediate();
  return {
    messages,
    element: (id) => elements.get(id),
    clickHandoff: () => listeners.get('handoff-btn:click')(),
  };
}

function assertPopupCourse(popup, url, courseSlug, lectureId, title) {
  assert.equal(popup.element('course-title').textContent, title);
  assert.equal(popup.element('course-meta').textContent, `${new URL(url).hostname} / ${courseSlug}`);
  assert.equal(popup.element('lecture-badge').hidden, false);
  assert.equal(popup.element('lecture-badge').textContent, lectureId === null ? 'Course' : `Lecture #${lectureId}`);
  assert.equal(popup.element('handoff-btn').disabled, false);
}

if (!isMainThread) {
  await runWorkerFixture();
} else {
  const cases = JSON.parse(readFileSync(new URL('../src-tauri/tests/handoff-urls.json', import.meta.url), 'utf8'));
  const helper = compileScript('course-url.js');
  const content = compileScript('content.js');
  const popup = compileScript('popup.js');
  const parser = createContext({ URL });
  helper.runInContext(parser);

  test('shared URLs agree in the parser, content reply and popup fallback', async (t) => {
    for (const [index, { url, courseSlug, lectureId }] of cases.entries()) {
      await t.test(`row ${index + 1}: ${url}`, async () => {
        const accepted = courseSlug !== null;
        const parsed = parser.lectraParseCourseUrl(url);
        if (accepted) {
          assert.deepEqual({ ...parsed }, { url: new URL(url).href, courseSlug, lectureId });
        } else {
          assert.equal(parsed, null);
        }

        // An unparseable URL cannot be the location of a running content script.
        if (URL.canParse(url)) {
          const reply = pageContext(helper, content, url);
          assert.equal(reply.isCoursePage, accepted);
          assert.equal(reply.courseSlug, courseSlug);
          assert.equal(reply.lectureId, lectureId);
          if (accepted) {
            assert.equal(reply.url, new URL(url).href);
            assert.equal(reply.title, 'Page heading');
          }
        }

        const ui = await openPopup(helper, popup, url);
        if (accepted) {
          assertPopupCourse(ui, url, courseSlug, lectureId, 'Active tab');
          await ui.clickHandoff();
          assert.deepEqual(ui.messages, [{ type: 'HANDOFF_COURSE', url: new URL(url).href, title: 'Active tab' }]);
        } else {
          assert.equal(ui.element('course-title').textContent, 'No Udemy course detected');
          assert.equal(ui.element('lecture-badge').hidden, true);
          assert.equal(ui.element('handoff-btn').disabled, true);
        }
      });
    }
  });

  test('popup accepts only the title from a matching normalized content URL', async () => {
    const url = 'https://www.udemy.com/course/current/learn/lecture/4321?preview=1#watch';
    const reply = {
      ...pageContext(helper, content, url),
      url: 'https://WWW.UDEMY.COM:443/course/current/learn/lecture/4321?preview=1#watch',
      courseSlug: 'wrong-slug',
      lectureId: 9876,
    };
    const ui = await openPopup(helper, popup, url, reply);
    assertPopupCourse(ui, url, 'current', 4321, 'Page heading');
    await ui.clickHandoff();
    assert.deepEqual(ui.messages, [{ type: 'HANDOFF_COURSE', url, title: 'Page heading' }]);
  });

  test('a stale content reply cannot replace the current course-only context', async () => {
    const url = 'https://www.udemy.com/course/current/learn/lecture/4321garbage';
    const reply = pageContext(helper, content, 'https://www.udemy.com/course/current/learn/lecture/4321');
    const ui = await openPopup(helper, popup, url, reply);
    assertPopupCourse(ui, url, 'current', null, 'Active tab');
    await ui.clickHandoff();
    assert.deepEqual(ui.messages, [{ type: 'HANDOFF_COURSE', url, title: 'Active tab' }]);
  });

  test('worker rejects invalid URLs without fetch and forwards normalized accepted URLs', { timeout: 5000 }, async (t) => {
    const worker = new Worker(new URL(import.meta.url));
    t.after(() => worker.terminate());
    const sendHandoff = async (url, signal) => {
      const reply = once(worker, 'message', { signal });
      worker.postMessage({ type: 'HANDOFF_COURSE', url, title: ' Worker test ' });
      const [value] = await reply;
      return value;
    };

    const normalizationCase = { url: ' HTTPS://WWW.UDEMY.COM:443/course/current/ ', courseSlug: 'current' };
    for (const [index, { url, courseSlug }] of [...cases, normalizationCase].entries()) {
      await t.test(`row ${index + 1}: ${url}`, async (row) => {
        const { result, requests } = await sendHandoff(url, row.signal);
        if (courseSlug === null) {
          assert.equal(result.ok, false);
          assert.equal(result.statusCode, null);
          assert.ok(result.error?.trim(), 'validation feedback should reach the caller');
          assert.deepEqual(requests, []);
        } else {
          assert.equal(result.ok, true);
          assert.equal(result.statusCode, 200);
          assert.deepEqual(requests, [{
            url: 'http://127.0.0.1:47720/api/v1/handoff',
            method: 'POST',
            headers: { 'Content-Type': 'application/json', 'X-Lectra-Pairing-Token': pairingToken },
            body: JSON.stringify({ url: new URL(url).href, title: 'Worker test' }),
          }]);
        }
      });
    }
  });
}
