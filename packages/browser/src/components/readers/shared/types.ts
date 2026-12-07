import type { FormatCapabilitiesLike, ReaderEngineValue } from '@stump/client'
import type { BookReaderSceneQuery } from '@stump/graphql'
import type { ComponentType } from 'react'

export type ReaderBook = NonNullable<BookReaderSceneQuery['mediaById']>

export type ReaderAdapterProps = {
	book: ReaderBook
	isIncognito: boolean
	initialPage?: number
	preferNative?: boolean
}

export type ReaderResolveOptions = {
	preferNative?: boolean
}

export type ReaderRegistration = {
	id: string
	engine: ReaderEngineValue
	matches: (capabilities: FormatCapabilitiesLike, options?: ReaderResolveOptions) => boolean
	Component: ComponentType<ReaderAdapterProps>
}
