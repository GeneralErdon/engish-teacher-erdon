import { useQueryClient } from '@tanstack/react-query'
import { Loader2, Sparkles } from 'lucide-react'
import { useId, useState } from 'react'

import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { notebookQuery } from '@/features/settings/use-notebook'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'

/** As the api's `MaterialRequest`. */
export const REQUEST_MAX = 500

/**
 * "Generate material": exercises or a guide, asked for in the learner's own words. The
 * note-taker makes it when it is free; `onRequested` announces that.
 */
export function GenerateMaterialDialog({ onRequested }: { onRequested: (text: string) => void }) {
  const queryClient = useQueryClient()
  const [open, setOpen] = useState(false)
  const [text, setText] = useState('')
  const field = useId()
  const counter = useId()
  const request = api.useMutation('post', '/v1/notebook/requests', {
    onSuccess: (view) => {
      queryClient.setQueryData(notebookQuery.queryKey, view)
      setOpen(false)
      setText('')
      onRequested('Requested. The note-taker will make it when it is free.')
    },
  })

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (!next) request.reset()
      }}
    >
      <DialogTrigger asChild>
        <Button>
          <Sparkles aria-hidden="true" />
          Generate material
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogTitle>Generate material</DialogTitle>
        <DialogDescription>
          Exercises or a guide: the note-taker writes it into your learning folder.
        </DialogDescription>
        <form
          className="flex flex-col gap-3"
          onSubmit={(event) => {
            event.preventDefault()
            if (text.trim()) request.mutate({ body: { text: text.trim() } })
          }}
        >
          <label htmlFor={field} className="text-sm font-medium">
            What would you like?
          </label>
          <textarea
            id={field}
            value={text}
            maxLength={REQUEST_MAX}
            rows={4}
            aria-describedby={counter}
            placeholder="Exercises on phrasal verbs with get"
            onChange={(event) => {
              setText(event.target.value.slice(0, REQUEST_MAX))
            }}
            className="border-input bg-background focus-visible:border-ring focus-visible:ring-ring/50 min-h-24 w-full rounded-md border px-3 py-2 text-sm outline-none focus-visible:ring-[3px]"
          />
          <p id={counter} className="text-muted-foreground text-right text-xs">
            {text.length}/{REQUEST_MAX}
          </p>
          {request.isError && (
            <Alert variant="destructive">
              <AlertDescription>{errorMessage(request.error)}</AlertDescription>
            </Alert>
          )}
          <Button type="submit" disabled={!text.trim() || request.isPending} className="self-end">
            {request.isPending && (
              <Loader2 aria-hidden="true" className="animate-spin motion-reduce:animate-none" />
            )}
            Send
          </Button>
        </form>
      </DialogContent>
    </Dialog>
  )
}
