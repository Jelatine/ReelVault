import { spawn } from 'node:child_process'
import { existsSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { resolve } from 'node:path'

// Each run owns a fresh library; never reuse a developer's database or credentials.
const data = mkdtempSync(resolve(tmpdir(), 'reelvault-e2e-'))
const incoming = mkdtempSync(resolve(tmpdir(), 'reelvault-incoming-'))
const exe = process.platform === 'win32' ? 'reelvault.exe' : 'reelvault'
const releaseBin = resolve('../server/target/release', exe)
const debugBin = resolve('../server/target/debug', exe)
const bin = existsSync(releaseBin) ? releaseBin : debugBin
const server = spawn(bin, [], {
  cwd: resolve('..'),
  stdio: 'inherit',
  env: {
    ...process.env,
    REELVAULT_DATA_DIR: data,
    REELVAULT_IMPORT_DIR: incoming,
    REELVAULT_STATIC_DIR: resolve('dist'),
    REELVAULT_HOST: '127.0.0.1',
    REELVAULT_PORT: '18089',
    REELVAULT_ADMIN_USER: 'e2e-admin',
    REELVAULT_ADMIN_PASSWORD: 'e2e-secret123',
    // Background decode checks would add jobs to lists the specs inspect.
    REELVAULT_INTEGRITY_CHECK: 'false',
  },
})
for (const signal of ['SIGTERM', 'SIGINT']) {
  process.on(signal, () => server.kill(signal))
}
server.on('error', (error) => {
  console.error(error)
  rmSync(data, { recursive: true, force: true })
  rmSync(incoming, { recursive: true, force: true })
  process.exit(1)
})
server.on('exit', (code) => {
  rmSync(data, { recursive: true, force: true })
  rmSync(incoming, { recursive: true, force: true })
  process.exit(code ?? 0)
})
