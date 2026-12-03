import { Outlet } from '@tanstack/react-router'
import { FolderTree } from 'lucide-react'
import { useState } from 'react'

import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { useMediaQuery, WIDE_QUERY } from '@/lib/use-media-query'

import { FileTree } from './file-tree'
import { useOpenPath } from './use-open-path'

/**
 * The library: the learning folder's tree beside the content (the progress panel, or a note).
 * On a phone the tree moves into a drawer opened by a "Files" button.
 */
export function LibraryLayout() {
  const wide = useMediaQuery(WIDE_QUERY)
  const openPath = useOpenPath()
  const [drawer, setDrawer] = useState(false)

  return (
    <div className="flex flex-col gap-6 md:grid md:grid-cols-[16rem_minmax(0,1fr)] md:items-start">
      {wide ? (
        <nav
          aria-label="Files"
          className="bg-card sticky top-10 flex max-h-[calc(100dvh-5rem)] flex-col gap-3 overflow-y-auto rounded-xl border p-3"
        >
          <FileTree openPath={openPath} />
        </nav>
      ) : (
        <Dialog open={drawer} onOpenChange={setDrawer}>
          <DialogTrigger asChild>
            <Button variant="outline" size="sm" className="self-start">
              <FolderTree aria-hidden="true" />
              Files
            </Button>
          </DialogTrigger>
          <DialogContent side="left">
            <DialogTitle>Files</DialogTitle>
            <DialogDescription className="sr-only">
              The notes in your learning folder.
            </DialogDescription>
            <FileTree
              openPath={openPath}
              onOpenNote={() => {
                setDrawer(false)
              }}
            />
          </DialogContent>
        </Dialog>
      )}
      <div className="min-w-0">
        <Outlet />
      </div>
    </div>
  )
}
