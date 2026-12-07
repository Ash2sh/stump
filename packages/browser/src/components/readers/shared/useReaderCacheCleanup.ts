import { useSDK } from '@stump/client'
import { useQueryClient } from '@tanstack/react-query'
import { useEffect } from 'react'

export function useReaderCacheCleanup() {
	const { sdk } = useSDK()
	const client = useQueryClient()

	useEffect(() => {
		return () => {
			client.invalidateQueries({
				exact: false,
				predicate: ({ queryKey: [root] }) => root === sdk.cacheKeys.bookReader,
			})
			client.invalidateQueries({ exact: false, queryKey: [sdk.cacheKeys.bookOverview] })
			client.invalidateQueries({ exact: false, queryKey: [sdk.cacheKeys.inProgress] })
		}
	}, [client, sdk.cacheKeys])
}
