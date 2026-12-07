import { lazy } from 'react'

import type { ReaderAdapterProps } from '../shared/types'

const NativePDFViewer = lazy(() => import('@/components/readers/pdf/NativePDFViewer'))

export function NativePdfReaderAdapter({ book }: ReaderAdapterProps) {
	return <NativePDFViewer id={book.id} />
}
