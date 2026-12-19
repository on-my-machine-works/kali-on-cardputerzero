// Runs the key handlers of the shipped Screen page: node --test remote-keyboard.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const page = readFileSync(new URL('../src/remote/page.html', import.meta.url), 'utf8');
const start = page.indexOf('const queue = [];');
const end = page.indexOf("for (const g of document.querySelectorAll('#dev g.ctl'))");
assert.ok(start >= 0 && end > start);

function keyboard(network) {
  const handlers = {};
  const keys = new Map();
  for (const [, id] of page.matchAll(/<g id="(key-[a-z0-9]+)"/g)) {
    keys.set(id, {
      id, classList: { add() {}, remove() {} },
      addEventListener(name, fn) { this[name] = fn; },
    });
  }
  const context = {
    document: { querySelectorAll: () => keys.values(), getElementById: id => keys.get(id) },
    addEventListener(name, fn) { handlers[name] = fn; },
    performance, modalOpen: () => false, FLIPPER_VIEWER: '?viewer=1',
    fetch: async (_, request) => network(JSON.parse(request.body)),
    setTimeout: (done) => setTimeout(done),
  };
  // Without a network, nothing is sent and events() reads what waits for /input.
  const queue = runInNewContext(page.slice(start, end) + `\nsending = ${!network}; queue;`, context);
  function events() {
    return Array.from(queue.splice(0), e => (e.tap ? '*' : e.down ? '+' : '-') + e.evdev + (e.ch || ''));
  }
  function tap(...caps) {
    for (const cap of caps) {
      const key = keys.get('key-' + cap);
      key.pointerdown({ preventDefault() {} });
      key.pointerup?.();
    }
    return events();
  }
  return { tap, handlers, events };
}

test('Fn shortcuts send complete chords once and leave plain letters unmodified', () => {
  const { tap } = keyboard();
  for (const [cap, code] of [['t', 20], ['g', 34], ['v', 47]]) {
    const chord = ['+29', '+42', '+' + code, '-' + code, '-42', '-29'];
    assert.deepEqual(tap('fn', cap), chord);
    assert.deepEqual(tap('ctrl', 'shift', 'fn', cap), chord);
    assert.deepEqual(tap(cap), ['+' + code + cap, '-' + code]);
  }
  for (const [cap, code] of [['h', 138], ['q', 164], ['w', 165], ['e', 163]]) {
    assert.deepEqual(tap('fn', cap), ['+' + code, '-' + code]);
  }
});

test('function keys and arrows preserve modifiers and symbols still type', () => {
  const { tap } = keyboard();
  assert.deepEqual(tap('ctrl', 'fn', '8'), ['+29', '+66', '-66', '-29']);
  assert.deepEqual(tap('fn', 'alt', '4'), ['+56', '+62', '-62', '-56']);
  assert.deepEqual(tap('ctrl', 'shift', 'fn', 'f'), ['+29', '+42', '+103', '-103', '-42', '-29']);
  assert.deepEqual(tap('fn', 'f'), ['+103', '-103']);
  assert.deepEqual(tap('sym', 'q'), ['+42', '+41~', '-41', '-42']);
  assert.deepEqual(tap('ctrl', 'c'), ['+29', '+46', '-46', '-29']);
});

test('Ctrl+V stays with the browser while Ctrl+Shift+V reaches the device', () => {
  const { handlers, events } = keyboard();
  const paste = { key: 'v', code: 'KeyV', ctrlKey: true };
  handlers.keydown(paste);
  assert.deepEqual(events(), []);
  const chord = [
    { key: 'Control', code: 'ControlLeft', ctrlKey: true },
    { key: 'Shift', code: 'ShiftLeft', ctrlKey: true, shiftKey: true },
    { ...paste, key: 'V', shiftKey: true },
  ];
  for (const e of chord) handlers.keydown({ ...e, preventDefault() {} });
  for (const e of chord.reverse()) handlers.keyup({ ...e, preventDefault() {} });
  assert.deepEqual(events(), ['+29', '+42', '+47', '-47', '-42', '-29']);
});

test('pasted text is typed without the held Ctrl, which stays down for the next paste', () => {
  for (const [code, ev] of [['ControlLeft', 29], ['ControlRight', 97]]) {
    const { handlers, events } = keyboard();
    const ctrl = { key: 'Control', code, ctrlKey: true, preventDefault() {} };
    const v = { key: 'v', code: 'KeyV', ctrlKey: true, preventDefault() {} };
    const clip = { clipboardData: { getData: () => 'cD\n' }, preventDefault() {} };
    const typed = ['-' + ev, '*46c', '+42', '*32D', '-42', '*28', '+' + ev];
    handlers.keydown(ctrl);
    assert.deepEqual(events(), ['+' + ev]);
    for (let i = 0; i < 2; i++) {
      handlers.keydown(v);
      handlers.paste(clip);
      handlers.keyup(v);
      assert.deepEqual(events(), typed);
    }
    handlers.keyup(ctrl);
    assert.deepEqual(events(), ['-' + ev]);
  }
});

test('a lost answer during a paste does not leave Ctrl down on the device', async () => {
  const down = new Set();
  const typed = [];
  let ctrlPresses = 0, failures = 0;
  const { handlers } = keyboard((key) => {
    if (failures === 1 || failures === 2) { failures++; throw new Error('still no link'); }
    if (key.tap || (key.down && key.evdev !== 29)) typed.push((down.has(29) ? '^' : '') + key.ch);
    else if (key.down) down.add(key.evdev);
    else down.delete(key.evdev);
    if (key.down && key.evdev === 29 && ++ctrlPresses === 2) { failures++; throw new Error('answer lost'); }
  });
  const press = (key, code, ctrlKey = false) => ({ key, code, ctrlKey, preventDefault() {} });
  const settle = () => new Promise((done) => setTimeout(done, 100));
  handlers.keydown(press('Control', 'ControlLeft', true));
  handlers.keydown(press('v', 'KeyV', true));
  handlers.paste({ clipboardData: { getData: () => 'ab' }, preventDefault() {} });
  handlers.keyup(press('Control', 'ControlLeft'));
  await settle();
  assert.deepEqual([...down], []);
  handlers.keydown(press('c', 'KeyC'));
  await settle();
  assert.deepEqual(typed, ['a', 'b', 'c']);
});
