import { Navigate, useParams, useSearchParams } from 'react-router'

import { usePaths } from '@/paths'

/**
 * Legacy native PDF reader route kept as a backward-compatible redirect into the unified reader.
 */
export default function PDFReaderScene() {
	const paths = usePaths()
	const { id } = useParams()
	const [search] = useSearchParams()

	if (!id) {
		throw new Error('Media ID is required')
	}

	const isIncognito = search.get('incognito') === 'true'
	return <Navigate to={paths.bookReader(id, { isIncognito, mode: 'native' })} replace />
}
