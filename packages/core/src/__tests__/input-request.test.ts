import { publicToolDefinition } from '../mcp-runtime.js';
import { TOOL_DEFINITIONS } from '../tools/definitions.js';
import { keyboardRequest, keyCodeName, mouseRequest } from '../tools/input-request.js';

describe('keyboardRequest', () => {
  it.each([
    [{ keyCode: 'E' }, { keyCode: 'E' }],
    [{ key: 'e', action: 'down' }, { keyCode: 'E', action: 'press' }],
    [{ key_code: 'Enum.KeyCode.LeftShift', action: 'keyUp' }, { keyCode: 'LeftShift', action: 'release' }],
    [{ keyCode: 'space', action: 'key_press', duration: 0.3 }, { keyCode: 'Space', action: 'tap', duration: 0.3 }],
    [{ text: 'hello', target: 'client-1' }, { text: 'hello', target: 'client-1' }],
  ])('reads %j as %j', (given, args) => {
    expect(keyboardRequest(given)).toEqual({ ok: true, args });
  });

  it('refuses a call with no key and no text, and says what to send', () => {
    expect(keyboardRequest({ action: 'press' })).toEqual({ ok: false, message: expect.stringContaining('keyCode: "E"') });
  });

  it('refuses an action with no clear meaning, and names the ones there are with the key it got', () => {
    const refused = keyboardRequest({ key: 'w', action: 'wiggle' });
    expect(refused).toEqual({ ok: false, message: expect.stringMatching(/"wiggle".*"tap".*"press".*"release".*keyCode: "W"/) });
  });

  it('keeps a key it does not know as written, for Studio to judge', () => {
    expect(keyCodeName('ButtonR2')).toBe('ButtonR2');
    expect(keyCodeName('7')).toBe('Seven');
  });
});

describe('mouseRequest', () => {
  it('reads the usual names of an action and a button', () => {
    expect(mouseRequest({ action: 'mouse_down', button: 'right', x: 1, y: 2 })).toEqual({ action: 'mouseDown', button: 'Right', x: 1, y: 2 });
    expect(mouseRequest({ action: 'moveTo', x: 1, y: 2 })).toEqual({ action: 'move', x: 1, y: 2 });
  });

  it('keeps what it does not know as written', () => {
    expect(mouseRequest({ action: 'drag', x: 1, y: 2 })).toEqual({ action: 'drag', x: 1, y: 2 });
  });
});

it('search_catalog promises no structured result, since its answer is plain text a client would refuse', () => {
  const definition = TOOL_DEFINITIONS.find((tool) => tool.name === 'search_catalog');
  expect(publicToolDefinition(definition!)).not.toHaveProperty('outputSchema');
});
