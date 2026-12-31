/**
 * The forms a model writes a key or a click in, turned into the tool's own:
 * `key: "e"` with `action: "down"` is `keyCode: "E"` with `action: "press"`.
 * What has no clear meaning is refused before anything reaches Studio, with the
 * call to send in its place.
 */

export type InputRequest = { ok: true; args: Record<string, unknown> } | { ok: false; message: string };

const KEY_FIELDS: ReadonlySet<string> = new Set(['keyCode', 'key_code', 'key', 'code']);

const KEY_ACTIONS: Readonly<Record<string, string>> = {
  tap: 'tap', keypress: 'tap',
  press: 'press', down: 'press', keydown: 'press',
  release: 'release', up: 'release', keyup: 'release',
};

const DIGIT_KEYS = ['Zero', 'One', 'Two', 'Three', 'Four', 'Five', 'Six', 'Seven', 'Eight', 'Nine'];

const KEY_NAMES: Readonly<Record<string, string>> = {
  ' ': 'Space', space: 'Space', spacebar: 'Space', enter: 'Return', return: 'Return', esc: 'Escape', escape: 'Escape', tab: 'Tab',
  backspace: 'Backspace', delete: 'Delete', shift: 'LeftShift', ctrl: 'LeftControl', control: 'LeftControl', alt: 'LeftAlt',
};

const MOUSE_ACTIONS: Readonly<Record<string, string>> = {
  click: 'click', leftclick: 'click', tap: 'click',
  mousedown: 'mouseDown', down: 'mouseDown', press: 'mouseDown',
  mouseup: 'mouseUp', up: 'mouseUp', release: 'mouseUp',
  move: 'move', moveto: 'move', scrollup: 'scrollUp', scrolldown: 'scrollDown',
};

const MOUSE_BUTTONS: Readonly<Record<string, string>> = { left: 'Left', right: 'Right', middle: 'Middle' };

const folded = (value: unknown): string => String(value).toLowerCase().replace(/[_-]/g, '');

/** An `Enum.KeyCode` name; one that is not a known short form goes on as written, for Studio to judge. */
export function keyCodeName(key: string): string {
  const name = key.replace(/^Enum\.KeyCode\./, '');
  if (/^[a-z]$/i.test(name)) return name.toUpperCase();
  if (/^\d$/.test(name)) return DIGIT_KEYS[Number(name)];
  return KEY_NAMES[name.toLowerCase()] ?? name;
}

export function keyboardRequest(given: Readonly<Record<string, unknown>>): InputRequest {
  const rest = Object.fromEntries(Object.entries(given).filter(([name]) => !KEY_FIELDS.has(name)));
  if (typeof given.text === 'string') return { ok: true, args: rest };
  const field = [...KEY_FIELDS].find((name) => typeof given[name] === 'string' && given[name] !== '');
  if (field === undefined) {
    return { ok: false, message: 'simulate_keyboard_input sent nothing: it needs keyCode, an Enum.KeyCode name (keyCode: "E"), or text for the focused TextBox (text: "hello").' };
  }
  const keyCode = keyCodeName(given[field] as string);
  if (given.action === undefined || given.action === null) return { ok: true, args: { ...rest, keyCode } };
  const action = KEY_ACTIONS[folded(given.action)];
  if (action === undefined) {
    return { ok: false, message: `simulate_keyboard_input sent nothing: "${String(given.action)}" is not an action. Send action: "tap" (down, then up after duration seconds), "press" (down only) or "release" (up only) with keyCode: "${keyCode}".` };
  }
  return { ok: true, args: { ...rest, keyCode, action } };
}

/** The same for a mouse call. An unknown action or button goes on as written: each way in says what it takes. */
export function mouseRequest(given: Readonly<Record<string, unknown>>): Record<string, unknown> {
  const action = typeof given.action === 'string' ? MOUSE_ACTIONS[folded(given.action)] : undefined;
  const button = typeof given.button === 'string' ? MOUSE_BUTTONS[folded(given.button)] : undefined;
  return { ...given, ...(action === undefined ? {} : { action }), ...(button === undefined ? {} : { button }) };
}
