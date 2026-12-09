import { ButtonOrLink, Heading, Text } from '@stump/components'

import { usePaths } from '@/paths'

import type { ReaderBook } from './types'

type Props = {
	book: Pick<ReaderBook, 'id' | 'resolvedName' | 'extension'>
}

export function UnsupportedFormatReader({ book }: Props) {
	const paths = usePaths()

	return (
		<div className="gap-4 p-6 flex min-h-screen flex-col items-center justify-center text-center">
			<Heading size="lg">Unsupported format</Heading>
			<Text variant="muted" className="max-w-md">
				Stump does not have a reader registered for{' '}
				<span className="font-medium text-foreground">{book.resolvedName}</span> (
				<code>.{book.extension || 'unknown'}</code>).
			</Text>
			<ButtonOrLink href={paths.bookOverview(book.id)} variant="secondary">
				Return to book overview
			</ButtonOrLink>
		</div>
	)
}
