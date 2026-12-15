import { Box } from '@hermes/ink'
import { memo } from 'react'

import type { Theme } from '../theme.js'

import { closesFence, FENCE_RE, Md } from './markdown.js'

// Split at the last blank line outside code or display maths. A later delta
// cannot change whether an earlier blank line was fenced. Scan each line once.
export const findStableBoundary = (text: string) => {
  const last = text.lastIndexOf('\n\n')
  let boundary = -1
  let codeFence: string | undefined
  let mathCloser: '$$' | '\\]' | null = null
  let start = 0

  while (start <= last) {
    const end = text.indexOf('\n', start)
    const line = text.slice(start, end).trim()

    if (codeFence) {
      if (closesFence(line, codeFence)) {
        codeFence = undefined
      }
    } else if (mathCloser) {
      if (line.endsWith(mathCloser)) {
        mathCloser = null
      }
    } else if (line.startsWith('$$') && (line.length < 4 || !line.endsWith('$$'))) {
      mathCloser = '$$'
    } else if (line.startsWith('\\[') && !line.endsWith('\\]')) {
      mathCloser = '\\]'
    } else {
      codeFence = line.match(FENCE_RE)?.[1]
    }

    if (!codeFence && !mathCloser && text[end + 1] === '\n') {
      boundary = end + 2
    }

    start = end + 1
  }

  return boundary
}

export const StreamingMd = memo(function StreamingMd({ compact, t, text }: StreamingMdProps) {
  const boundary = findStableBoundary(text)

  if (boundary < 0 || boundary === text.length) {
    return <Md compact={compact} t={t} text={text} />
  }

  // Stack the memoised prefix and changing tail even inside a row.
  return (
    <Box flexDirection="column">
      <Md compact={compact} t={t} text={text.slice(0, boundary)} />
      <Md compact={compact} t={t} text={text.slice(boundary)} />
    </Box>
  )
})

interface StreamingMdProps {
  compact?: boolean
  t: Theme
  text: string
}
