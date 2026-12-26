import * as fs from 'fs';
import * as path from 'path';
import * as vm from 'vm';
import { build as esbuildBuild } from 'esbuild';
import { describe, expect, jest, test } from '@jest/globals';

/**
 * The plugin's undo step and its way back, run outside Studio. Studio's execute_luau records around every call, so
 * the plugin opens no recording of its own there: a call is undoable all the same, and one that fails puts back what
 * it changed itself.
 */

function repositoryRoot(): string {
  const cwd = process.cwd();
  return fs.existsSync(path.join(cwd, 'studio-plugin')) ? cwd : path.resolve(cwd, '../..');
}

async function loadModule<T>(file: string, globals: Record<string, unknown>): Promise<T> {
  const built = await esbuildBuild({
    entryPoints: [path.join(repositoryRoot(), 'studio-plugin/src/modules', file)],
    bundle: true, write: false, platform: 'node', format: 'cjs', target: 'node20', logLevel: 'silent',
  });
  const commonJsModule = { exports: {} as T };
  const context = vm.createContext({
    module: commonJsModule,
    exports: commonJsModule.exports,
    pcall: (callback: () => unknown): [boolean, unknown] => {
      try {
        return [true, callback()];
      } catch (error) {
        return [false, error];
      }
    },
    tostring: (value: unknown) => (value instanceof Error ? value.message : String(value)),
    ...globals,
  });
  vm.runInContext('Array.prototype.size = function() { return this.length; };', context);
  vm.runInContext(built.outputFiles[0].text, context);
  return commonJsModule.exports;
}

type Recording = {
  enableHistory: () => void;
  beginRecording: (name: string) => string | undefined;
  finishRecording: (id: string | undefined, commit: boolean) => void;
};

async function recordingWith(own: string | undefined, inProgress: boolean) {
  const finished = jest.fn();
  const enabled = jest.fn();
  const history = {
    SetEnabled: enabled,
    TryBeginRecording: () => own,
    IsRecordingInProgress: () => inProgress,
    FinishRecording: finished,
  };
  const recording = await loadModule<Recording>('Recording.ts', {
    game: { GetService: () => history },
    Enum: { FinishRecordingOperation: { Commit: 'commit', Cancel: 'cancel' } },
  });
  return { recording, finished, enabled };
}

describe('the plugin undo step', () => {
  test('a call inside the recording Studio holds is an undo step, and is left to Studio to finish', async () => {
    const { recording, finished } = await recordingWith(undefined, true);
    const id = recording.beginRecording('Rig Dog');
    expect(id).toBeDefined();
    recording.finishRecording(id, true);
    recording.finishRecording(id, false);
    expect(finished).not.toHaveBeenCalled();
  });

  test('with no recording open and none to be had, a call is not undoable', async () => {
    const { recording } = await recordingWith(undefined, false);
    expect(recording.beginRecording('Rig Dog')).toBeUndefined();
  });

  test('the history is turned on where Studio records nothing, as with no window, and is left alone elsewhere', async () => {
    const headless = await recordingWith(undefined, false);
    headless.recording.enableHistory();
    expect(headless.enabled.mock.calls).toEqual([[true]]);
    const windowed = await recordingWith(undefined, true);
    windowed.recording.enableHistory();
    expect(windowed.enabled).not.toHaveBeenCalled();
  });

  test('a recording of its own is committed or cancelled', async () => {
    const { recording, finished } = await recordingWith('own-1', true);
    const id = recording.beginRecording('Rig Dog');
    recording.finishRecording(id, true);
    recording.finishRecording(id, false);
    expect(finished.mock.calls).toEqual([['own-1', 'commit'], ['own-1', 'cancel']]);
  });
});

type Changes = {
  set: (target: object, property: string, value: unknown) => void;
  run: (change: () => void, back: () => void) => void;
  add: (made: object, parent: object) => void;
  remove: (target: object) => void;
  undo: () => string[];
};

describe('the way back of a call that fails', () => {
  const start = async () => (await loadModule<{ placeChanges: () => Changes }>('PlaceChanges.ts', {})).placeChanges();

  test('puts every change back, the last one first', async () => {
    const changes = await start();
    const model = { Name: 'Dog' };
    const motor: { Parent?: object } = { Parent: model };
    const made = { Parent: undefined as object | undefined, destroyed: false, Destroy() { this.destroyed = true; this.Parent = undefined; } };
    const part = { Anchored: true };
    changes.remove(motor);
    changes.add(made, model);
    changes.set(part, 'Anchored', false);
    changes.set(part, 'Anchored', 'again');
    expect([motor.Parent, made.Parent, part.Anchored]).toEqual([undefined, model, 'again']);

    expect(changes.undo()).toHaveLength(0);
    expect(motor.Parent).toBe(model);
    expect(made.destroyed).toBe(true);
    expect(part.Anchored).toBe(true);
  });

  test('a change that fails halfway goes back too, and one that cannot go back is named without stopping the rest', async () => {
    const changes = await start();
    const part = { Size: 1 };
    changes.set(part, 'Size', 2);
    changes.run(() => undefined, () => { throw new Error('locked'); });
    expect(() => changes.run(() => { part.Size = 3; throw new Error('refused'); }, () => { part.Size = 2; })).toThrow('refused');
    expect([...changes.undo()]).toEqual(['locked']);
    expect(part.Size).toBe(1);
  });
});
