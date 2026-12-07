import { graphql } from '@stump/graphql'
import { QueryClient, QueryClientContext, useQuery } from '@tanstack/react-query'
import { useContext } from 'react'

import { useSDKSafe } from '../sdk/context'
import { DEFAULT_SUPPORTED_FORMATS, SupportedFormatInfo } from '../utils/formatCapabilities'

const supportedFormatsQuery = graphql(`
	query SupportedFormats {
		supportedFormats {
			id
			displayName
			extensions
			mimeType
			uploadAcceptMimes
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
		}
	}
`)

const fallbackQueryClient = new QueryClient()

export function useSupportedFormats(): {
	formats: SupportedFormatInfo[]
	isLoading: boolean
} {
	const existingQueryClient = useContext(QueryClientContext)
	const sdkContext = useSDKSafe()
	const hasProviders = Boolean(existingQueryClient && sdkContext?.sdk)

	const { data, isLoading } = useQuery(
		{
			enabled: hasProviders,
			gcTime: Infinity,
			queryFn: () => {
				if (!sdkContext?.sdk) {
					return Promise.resolve({ supportedFormats: DEFAULT_SUPPORTED_FORMATS })
				}
				return sdkContext.sdk.execute(supportedFormatsQuery)
			},
			queryKey: ['supportedFormats'],
			staleTime: Infinity,
		},
		existingQueryClient ?? fallbackQueryClient,
	)

	return {
		formats: data?.supportedFormats ?? DEFAULT_SUPPORTED_FORMATS,
		isLoading: hasProviders && isLoading,
	}
}
