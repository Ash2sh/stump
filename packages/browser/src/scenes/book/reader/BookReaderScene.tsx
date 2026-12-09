import { resolveFormatCapabilities, useSDK, useSuspenseGraphQL } from '@stump/client'
import { BookReaderSceneQuery, graphql } from '@stump/graphql'
import { Suspense, useEffect, useMemo } from 'react'
import { useNavigate, useParams, useSearchParams } from 'react-router'

import { resolveReader } from '@/components/readers/registry'
import { ReaderShell } from '@/components/readers/shared/ReaderShell'
import { UnsupportedFormatReader } from '@/components/readers/shared/UnsupportedFormatReader'
import { usePaths } from '@/paths'

export const BOOK_READER_SCENE_QUERY = graphql(`
	query BookReaderScene($id: ID!) {
		mediaById(id: $id) {
			id
			resolvedName
			pages
			extension
			capabilities {
				defaultReader
				supportsNativeViewer
				progressModel
				thumbnail
				supportsPageAnalysis
				supportsReadium
				supportsSearch
				supportsOpdsPse
				supportsKoboSync
			}
			readProgress {
				percentageCompleted
				page
				elapsedSeconds
			}
			libraryConfig {
				defaultReadingImageScaleFit
				defaultReadingMode
				defaultReadingDir
			}
			analysisData {
				dimensions {
					height
					width
				}
			}
			nextInSeries(pagination: { cursor: { limit: 1 } }) {
				nodes {
					id
					name: resolvedName
					thumbnail {
						url
					}
				}
			}
		}
	}
`)

export default function BookReaderSceneContainer() {
	const paths = usePaths()
	const navigate = useNavigate()

	const { id } = useParams()
	const { sdk } = useSDK()
	const {
		data: { mediaById: media },
	} = useSuspenseGraphQL(BOOK_READER_SCENE_QUERY, sdk.cacheKey('bookReader', [id]), {
		id: id || '',
	})

	useEffect(() => {
		if (!media) {
			navigate(paths.notFound(), { replace: true })
		}
	}, [media, navigate, paths])

	if (!media) {
		return null
	}

	return (
		<Suspense>
			<BookReaderScene book={media} />
		</Suspense>
	)
}

type Props = {
	book: NonNullable<BookReaderSceneQuery['mediaById']>
}

function BookReaderScene({ book }: Props) {
	const [search] = useSearchParams()

	const pageParam = search.get('page')
	const isIncognito = search.get('incognito') === 'true'
	const preferNative = search.get('mode') === 'native' || search.get('stream') === 'false'

	const initialPage = useMemo(() => {
		if (!pageParam) return undefined
		const parsed = parseInt(pageParam, 10)
		return Number.isFinite(parsed) && parsed > 0 ? parsed : undefined
	}, [pageParam])

	const capabilities = useMemo(
		() => resolveFormatCapabilities(book.extension, book.capabilities),
		[book.capabilities, book.extension],
	)

	const registration = useMemo(
		() => resolveReader(capabilities, { preferNative }),
		[capabilities, preferNative],
	)

	const Adapter = registration?.Component

	return (
		<ReaderShell title={book.resolvedName}>
			{Adapter ? (
				<Adapter
					book={book}
					isIncognito={isIncognito}
					initialPage={initialPage}
					preferNative={preferNative}
				/>
			) : (
				<UnsupportedFormatReader book={book} />
			)}
		</ReaderShell>
	)
}
