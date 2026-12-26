/** @type {import('jest').Config} */
export default {
  preset: 'ts-jest/presets/default-esm',
  testEnvironment: 'node',
  globalSetup: '<rootDir>/jest.temp.cjs',
  globalTeardown: '<rootDir>/jest.temp.cjs',
  setupFiles: ['<rootDir>/jest.setup.cjs'],
  extensionsToTreatAsEsm: ['.ts'],
  moduleNameMapper: {
    '^(\\.{1,2}/.*)\\.js$': '$1',
  },
  transform: {
    '^.+\\.tsx?$': ['ts-jest', {
      useESM: true,
      tsconfig: {
        module: 'esnext',
        target: 'esnext',
        lib: ['esnext'],
        allowJs: true,
        esModuleInterop: true,
        moduleResolution: 'node',
        // Transpile only: `npm run typecheck` already type-checks src/, tests included, and
        // a full type-check per test file cost about 30 s of each worker's time.
        isolatedModules: true
      }
    }],
  },
  testMatch: [
    '**/__tests__/**/*.test.ts',
    '**/*.test.ts'
  ],
  collectCoverageFrom: [
    'src/**/*.ts',
    '!src/**/*.d.ts',
    '!src/index.ts',
  ],
  coverageDirectory: 'coverage',
  coverageReporters: ['text', 'lcov', 'html'],
  // Passed to each module as a variable. A test file runs in a context of its own, where every read of a global goes
  // through an interceptor: a loop that calls Math for each pixel or byte spent most of its time there.
  sandboxInjectedGlobals: ['Math'],
  // Jest leaves a core for itself, but its own process only waits for the workers.
  maxWorkers: '100%',
  // Ends a hang. A test that takes seconds alone passed 30 s when the whole CI shared the CPUs.
  testTimeout: 120_000,
};
