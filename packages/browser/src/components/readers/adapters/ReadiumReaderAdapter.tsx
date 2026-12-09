import { lazy } from 'react'

import type { ReaderAdapterProps } from '../shared/types'

const ReadiumWebReader = lazy(() => import('@/components/readers/epub/readium/ReadiumWebReader'))

export function ReadiumReaderAdapter({ book, isIncognito }: ReaderAdapterProps) {
	return <ReadiumWebReader id={book.id} isIncognito={isIncognito} />
}
