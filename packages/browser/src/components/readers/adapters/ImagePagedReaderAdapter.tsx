import { ReadingMode } from '@stump/graphql'
import { lazy, useEffect } from 'react'
import { useNavigate } from 'react-router'

import { usePaths } from '@/paths'
import { useBookPreferences } from '@/scenes/book/reader/useBookPreferences'

import type { ReaderAdapterProps } from '../shared/types'
import { usePagedProgressSync } from '../shared/usePagedProgressSync'

const ImageBasedReader = lazy(() => import('@/components/readers/imageBased/ImageBasedReader'))

export function ImagePagedReaderAdapter({ book, isIncognito, initialPage }: ReaderAdapterProps) {
	const paths = usePaths()
	const navigate = useNavigate()
	const updateProgress = usePagedProgressSync({ book, isIncognito })
	const {
		bookPreferences: { readingMode, animatedReader },
	} = useBookPreferences({ book })

	useEffect(() => {
		if (!initialPage && readingMode === ReadingMode.Paged && !animatedReader) {
			navigate(paths.bookReader(book.id, { isIncognito, page: 1 }), { replace: true })
		} else if (!!initialPage && initialPage > book.pages) {
			navigate(paths.bookReader(book.id, { isIncognito, page: book.pages }), { replace: true })
		}
	}, [animatedReader, book.id, book.pages, initialPage, isIncognito, navigate, paths, readingMode])

	return (
		<ImageBasedReader
			media={book}
			isIncognito={isIncognito}
			initialPage={initialPage}
			onProgress={updateProgress}
		/>
	)
}
