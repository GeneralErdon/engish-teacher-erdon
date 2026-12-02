import { api } from '@/lib/api/client'

/** The learning folder's settings and status (`GET /v1/notebook`). */
export const notebookQuery = api.queryOptions('get', '/v1/notebook')
