import { readFileSync } from 'node:fs'

import { describe, expect, it } from 'vitest'

import { findSlashCommand, SLASH_COMMANDS } from '../app/slash/registry.js'
import { stripJsonComments } from '../lib/terminalSetup.js'

const MUTATING_COMMANDS = [
  'background',
  'branch',
  'browser',
  'busy',
  'clear',
  'compress',
  'fast',
  'model',
  'new',
  'personality',
  'queue',
  'reasoning',
  'reload-mcp',
  'retry',
  'rollback',
  'steer',
  'stop',
  'title',
  'tools',
  'undo',
  'verbose',
  'voice',
  'yolo'
] as const

// Use the same catalogue boundary as hermes-parity-tools' upstream slash gate.
const source = readFileSync(new URL('../../../crates/hermes-cli/src/commands/command_catalog.rs', import.meta.url), 'utf8')

const readCatalogue = (src: string) => {
  const catalogue = stripJsonComments(src).split('pub const SLASH_COMMANDS')[1]?.split('];')[0] ?? ''

  return new Set(Array.from(catalogue.matchAll(/\(\s*"\/([^"]+)"/g), match => match[1]))
}

const commands = readCatalogue(source)

describe('slash parity matrix', () => {
  it('ignores commented tuples without truncating a description containing a URL', () => {
    const names = readCatalogue(`pub const SLASH_COMMANDS: &[(&str, &str)] = &[
      // ("/one", "inactive"),
      /* ("/two", "inactive"), */
      ("/live", "https://example.org"), ("/next", "active")
    ];`)

    expect([...names]).toEqual(['live', 'next'])
  })

  it.each(MUTATING_COMMANDS)('keeps /%s in the Rust catalogue and routes it before the generic fallback', name => {
    expect(commands.has(name)).toBe(true)
    expect(findSlashCommand(name)?.run).toBeTypeOf('function')
  })

  it('routes every command and alias to its registered handler', () => {
    for (const command of SLASH_COMMANDS) {
      for (const name of [command.name, ...(command.aliases ?? [])]) {
        expect(findSlashCommand(name), name).toBe(command)
      }
    }
  })
})
