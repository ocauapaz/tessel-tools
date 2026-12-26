// Every temporary folder of a run goes in one: most test files and jest.setup.cjs make folders that nobody deletes. Jest
// calls this before the first file, to make it, and after the last one, to remove it. os.tmpdir() reads these variables,
// and the workers start after this and inherit them. Jest's own cache keeps its folder: its path was read before this ran.
const { mkdtempSync, rmSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');

module.exports = () => {
  const made = process.env.TESSEL_TEST_TEMP;
  if (!made) {
    const folder = mkdtempSync(join(tmpdir(), 'tessel-core-tests-'));
    for (const name of ['TESSEL_TEST_TEMP', 'TEMP', 'TMP', 'TMPDIR']) process.env[name] = folder;
    return;
  }
  try {
    // A program that a test started can hold its folder a moment longer.
    rmSync(made, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  } catch (error) {
    // The tests are over and their result stands.
    console.warn(`The temporary folder of this run stays: ${error.message}`);
  }
};
