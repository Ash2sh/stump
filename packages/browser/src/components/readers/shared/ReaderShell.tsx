import { ReactNode, Suspense } from 'react'
import { ErrorBoundary } from 'react-error-boundary'

import { AppTitle } from '@/AppTitle'
import { ErrorFallback } from '@/components/ErrorFallback'

import { useReaderCacheCleanup } from './useReaderCacheCleanup'

type Props = {
	title: string
	children: ReactNode
}

export function ReaderShell({ title, children }: Props) {
	useReaderCacheCleanup()

	return (
		<>
			<AppTitle title={title} />
			<ErrorBoundary FallbackComponent={ErrorFallback}>
				<Suspense>{children}</Suspense>
			</ErrorBoundary>
		</>
	)
}
