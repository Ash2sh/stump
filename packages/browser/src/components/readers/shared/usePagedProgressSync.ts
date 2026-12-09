import { useGraphQLMutation } from '@stump/client'
import { graphql } from '@stump/graphql'
import { useCallback, useEffect, useRef } from 'react'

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
	const currentBookIdRef = useRef(book.id)
	const lastSyncedElapsedRef = useRef(book.readProgress?.elapsedSeconds ?? 0)
	const lastSyncedPageRef = useRef<number | null | undefined>(book.readProgress?.page)

	useEffect(() => {
		if (currentBookIdRef.current !== book.id) {
			currentBookIdRef.current = book.id
			lastSyncedElapsedRef.current = book.readProgress?.elapsedSeconds ?? 0
			lastSyncedPageRef.current = book.readProgress?.page
		}
	}, [book.id, book.readProgress?.elapsedSeconds, book.readProgress?.page])

	const { mutate } = useGraphQLMutation(mutation, {
		onError: (err) => {
			console.error(err)
		},
	})

	return useCallback(
		(page: number, elapsedSeconds: number) => {
			if (isIncognito) return
			if (lastSyncedPageRef.current === page) return

			const bookId = book.id
			const delta = Math.max(0, elapsedSeconds - lastSyncedElapsedRef.current)

			mutate(
				{
					id: bookId,
					input: {
						paged: {
							elapsedSecondsDelta: delta > 0 ? delta : undefined,
							page,
						},
					},
				},
				{
					onSuccess: () => {
						if (currentBookIdRef.current === bookId) {
							lastSyncedPageRef.current = page
							lastSyncedElapsedRef.current = Math.max(lastSyncedElapsedRef.current, elapsedSeconds)
						}
					},
				},
			)
		},
		[book.id, isIncognito, mutate],
	)
}
