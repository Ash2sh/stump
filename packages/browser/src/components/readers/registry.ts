import type { FormatCapabilitiesLike } from '@stump/client'

import { ImagePagedReaderAdapter } from './adapters/ImagePagedReaderAdapter'
import { NativePdfReaderAdapter } from './adapters/NativePdfReaderAdapter'
import { ReadiumReaderAdapter } from './adapters/ReadiumReaderAdapter'
import type { ReaderRegistration, ReaderResolveOptions } from './shared/types'

export const READER_REGISTRY: readonly ReaderRegistration[] = [
	{
		Component: NativePdfReaderAdapter,
		engine: 'NATIVE_DOCUMENT',
		id: 'native-pdf',
		matches: (capabilities, options) =>
			Boolean(options?.preferNative && capabilities.supportsNativeViewer) ||
			capabilities.defaultReader === 'NATIVE_DOCUMENT',
	},
	{
		Component: ReadiumReaderAdapter,
		engine: 'REFLOWABLE',
		id: 'readium',
		matches: (capabilities) =>
			capabilities.defaultReader === 'REFLOWABLE' && capabilities.supportsReadium,
	},
	{
		Component: ImagePagedReaderAdapter,
		engine: 'IMAGE_PAGED',
		id: 'image-paged',
		matches: (capabilities) =>
			capabilities.defaultReader === 'IMAGE_PAGED' &&
			(capabilities.supportsPageAnalysis ||
				capabilities.supportsOpdsPse ||
				capabilities.thumbnail === 'ANY_PAGE'),
	},
]

export function resolveReader(
	capabilities: FormatCapabilitiesLike,
	options?: ReaderResolveOptions,
): ReaderRegistration | undefined {
	return READER_REGISTRY.find((entry) => entry.matches(capabilities, options))
}
