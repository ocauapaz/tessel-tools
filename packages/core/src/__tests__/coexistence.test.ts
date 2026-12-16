import { authTokenFilePath } from '../auth.js';
import { DEFAULT_BRIDGE_PORT } from '../server.js';

// Tessel runs next to Roqer on the same computer: its bridge must not take
// Roqer's port, and its token must not be Roqer's file.
it("uses Tessel's own port and token file", () => {
  expect(DEFAULT_BRIDGE_PORT).toBe(58751);
  expect(authTokenFilePath().replace(/\\/g, '/')).toMatch(/\/\.tessel-mcp\/auth-token$/);
});
