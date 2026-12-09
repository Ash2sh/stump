import { Navigate, useParams, useSearchParams } from 'react-router'

import { usePaths } from '@/paths'

/**
 * Legacy EPUB reader route kept as a backward-compatible redirect into the unified reader.
 */
export default function EpubReaderScene() {
	const paths = usePaths()
	const { id } = useParams()
	const [search] = useSearchParams()

	if (!id) {
		throw new Error('Media id is required')
	}

	const isIncognito = search.get('incognito') === 'true'
	return <Navigate to={paths.bookReader(id, { isIncognito })} replace />
}
