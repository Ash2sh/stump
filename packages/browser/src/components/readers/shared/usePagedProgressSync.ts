import { useGraphQLMutation } from '@stump/client'
import { graphql } from '@stump/graphql'
import { useCallback, useRef } from 'react'

import type { ReaderBook } from './types'

const mutation = graphql(`
	mutation UpdateReadProgress($id: ID!, $input: MediaProgressInput!) {
		updateMediaProgress(id: $id, input: $input) {
			__typename
		}
	}
`)

export function usePagedProgressSync({
	book,
	isIncognito,
}: {
	book: ReaderBook
	isIncognito: boolean
}) {
	const lastSyncedElapsedRef = useRef(book.readProgress?.elapsedSeconds ?? 0)
	const pendingSyncedElapsedRef = useRef(book.readProgress?.elapsedSeconds ?? 0)

	const { mutate } = useGraphQLMutation(mutation, {
		onError: (err) => {
			console.error(err)
		},
		onSuccess: () => {
			lastSyncedElapsedRef.current = pendingSyncedElapsedRef.current
		},
	})

	return useCallback(
		(page: number, elapsedSeconds: number) => {
			if (isIncognito) return
			if (book.readProgress?.page === page) return

			const delta = Math.max(0, elapsedSeconds - lastSyncedElapsedRef.current)
			pendingSyncedElapsedRef.current = elapsedSeconds

			mutate({
				id: book.id,
				input: {
					paged: {
						elapsedSecondsDelta: delta > 0 ? delta : undefined,
						page,
					},
				},
			})
		},
		[book.id, book.readProgress?.page, isIncognito, mutate],
	)
}
