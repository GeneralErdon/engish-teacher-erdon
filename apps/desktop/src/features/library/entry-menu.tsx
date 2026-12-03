import { Ellipsis, PencilLine, Trash2 } from 'lucide-react'
import {
  AlertDialog as AlertDialogPrimitive,
  ContextMenu as ContextMenuPrimitive,
  DropdownMenu as DropdownMenuPrimitive,
} from 'radix-ui'
import { useId, useRef, type ComponentType, type ReactNode, type Ref } from 'react'

import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { api } from '@/lib/api/client'
import { errorMessage } from '@/lib/api/errors'
import { cn } from '@/lib/utils'

import type { TreeNode } from './tree-model'
import { displayName } from './tree-storage'

/** What an entry's menu does: each action, and where focus goes when it closes with none. */
interface MenuActions {
  node: TreeNode
  onRename: () => void
  onDelete: () => void
  /** The menu closed without an action: focus goes back to the entry. */
  onDismiss: () => void
}

/** The props a menu item takes, in a dropdown or a context menu alike. */
interface ItemProps {
  disabled?: boolean
  onSelect?: (event: Event) => void
  className?: string
  'aria-label'?: string
  'aria-describedby'?: string | undefined
  children?: ReactNode
}

const CONTENT =
  'bg-popover text-popover-foreground data-[state=open]:animate-in data-[state=open]:fade-in-0 z-50 min-w-44 rounded-md border p-1 shadow-md motion-reduce:animate-none'
const ITEM =
  'data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground data-[disabled]:text-muted-foreground flex cursor-default flex-col gap-0.5 rounded-sm px-2 py-1.5 text-sm outline-none select-none'

/**
 * Rename and Delete. One the note-taker needs kept is disabled, its reason as the item's
 * description ("The note-taker keeps this here.").
 */
function Items({
  Item,
  node,
  onChosen,
}: {
  Item: ComponentType<ItemProps>
  node: TreeNode
  onChosen: (action: 'rename' | 'delete') => void
}) {
  const renameReason = useId()
  const deleteReason = useId()
  const actions = [
    {
      action: 'rename' as const,
      label: 'Rename',
      icon: PencilLine,
      reason: node.protection.rename,
      reasonId: renameReason,
    },
    {
      action: 'delete' as const,
      label: 'Delete',
      icon: Trash2,
      reason: node.protection.delete,
      reasonId: deleteReason,
    },
  ]
  return actions.map(({ action, label, icon: Icon, reason, reasonId }) => (
    <Item
      key={action}
      disabled={Boolean(reason)}
      aria-label={label}
      aria-describedby={reason ? reasonId : undefined}
      onSelect={() => {
        onChosen(action)
      }}
      className={cn(ITEM, action === 'delete' && !reason && 'text-destructive')}
    >
      <span className="flex items-center gap-2">
        <Icon aria-hidden="true" className="size-4" />
        {label}
      </span>
      {reason && (
        <span id={reasonId} className="pl-6 text-xs">
          {reason}
        </span>
      )}
    </Item>
  ))
}

/**
 * Runs the chosen action, and takes focus back to the entry when the menu closes without one
 * and focus went with it (Radix would give it to the "⋯", which is not a tab stop; a chosen
 * action moves it itself).
 */
function useMenuFocus({ onRename, onDelete, onDismiss }: Omit<MenuActions, 'node'>) {
  const chosen = useRef(false)
  return {
    onChosen: (action: 'rename' | 'delete') => {
      chosen.current = true
      if (action === 'rename') onRename()
      else onDelete()
    },
    onCloseAutoFocus: (event: Event) => {
      event.preventDefault()
      // Only when focus was lost with the menu (Esc): not when it moved on (another menu).
      const active = document.activeElement
      const lost = !active || active === document.body
      if (!chosen.current && lost) onDismiss()
      chosen.current = false
    },
  }
}

/**
 * An entry's "⋯" button and its menu. In the tree (`row`) it is not a tab stop (the tree has
 * one, its entry): from the keyboard, Shift+F10 or the menu key opens it (`open`). In a note's
 * header it is an ordinary button, always shown.
 */
export function EntryActions({
  open,
  onOpenChange,
  variant = 'row',
  triggerRef,
  ...actions
}: MenuActions & {
  open: boolean
  onOpenChange: (open: boolean) => void
  variant?: 'row' | 'header'
  triggerRef?: Ref<HTMLButtonElement>
}) {
  const { onChosen, onCloseAutoFocus } = useMenuFocus(actions)
  const header = variant === 'header'
  return (
    // Not modal: a small menu beside its entry; the tree stays readable and clickable.
    <DropdownMenuPrimitive.Root modal={false} open={open} onOpenChange={onOpenChange}>
      <DropdownMenuPrimitive.Trigger asChild>
        <button
          ref={triggerRef}
          type="button"
          {...(header ? {} : { tabIndex: -1 })}
          aria-label={`Actions for ${displayName(actions.node)}`}
          onClick={(event) => {
            // The entry's row opens the note or the folder: the "⋯" only opens its menu.
            event.stopPropagation()
          }}
          className={cn(
            'text-muted-foreground hover:text-foreground focus-visible:ring-ring/50 shrink-0 rounded outline-none focus-visible:ring-2',
            header
              ? 'hover:bg-accent border p-1.5'
              : 'hover:bg-background ml-auto p-0.5 opacity-0 group-hover/row:opacity-100 focus-visible:opacity-100 data-[state=open]:opacity-100 [@media(hover:none)]:opacity-100',
          )}
        >
          <Ellipsis aria-hidden="true" className="size-4" />
        </button>
      </DropdownMenuPrimitive.Trigger>
      <DropdownMenuPrimitive.Portal>
        <DropdownMenuPrimitive.Content
          align={header ? 'end' : 'start'}
          sideOffset={4}
          onCloseAutoFocus={onCloseAutoFocus}
          className={CONTENT}
        >
          <Items Item={DropdownMenuPrimitive.Item} node={actions.node} onChosen={onChosen} />
        </DropdownMenuPrimitive.Content>
      </DropdownMenuPrimitive.Portal>
    </DropdownMenuPrimitive.Root>
  )
}

/** The same menu on a right click (or a long press) on the entry's row, `children`. */
export function EntryContextMenu({ children, ...actions }: MenuActions & { children: ReactNode }) {
  const { onChosen, onCloseAutoFocus } = useMenuFocus(actions)
  return (
    <ContextMenuPrimitive.Root modal={false}>
      <ContextMenuPrimitive.Trigger asChild>{children}</ContextMenuPrimitive.Trigger>
      <ContextMenuPrimitive.Portal>
        <ContextMenuPrimitive.Content onCloseAutoFocus={onCloseAutoFocus} className={CONTENT}>
          <Items Item={ContextMenuPrimitive.Item} node={actions.node} onChosen={onChosen} />
        </ContextMenuPrimitive.Content>
      </ContextMenuPrimitive.Portal>
    </ContextMenuPrimitive.Root>
  )
}

/**
 * "Move «name» to the trash?": asked before an entry goes to `.trash/` in the learning folder.
 * A refusal keeps it open, saying why.
 */
export function TrashDialog({
  node,
  onCancel,
  onTrashed,
  onClosed,
}: {
  node: TreeNode
  onCancel: () => void
  onTrashed: (path: string) => void
  /** The dialog is gone: focus goes back to the tree. */
  onClosed: () => void
}) {
  const trash = api.useMutation('delete', '/v1/library/entries', {
    onSuccess: () => {
      onTrashed(node.path)
    },
  })
  const name = displayName(node)
  return (
    <AlertDialogPrimitive.Root
      open
      onOpenChange={(open) => {
        if (!open) onCancel()
      }}
    >
      <AlertDialogPrimitive.Portal>
        <AlertDialogPrimitive.Overlay className="data-[state=open]:animate-in data-[state=open]:fade-in-0 fixed inset-0 z-40 bg-black/45 motion-reduce:animate-none" />
        <AlertDialogPrimitive.Content
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            onClosed()
          }}
          className="bg-card text-card-foreground data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 fixed top-1/2 left-1/2 z-50 flex w-[calc(100vw-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 flex-col gap-4 rounded-xl border p-6 shadow-lg outline-none motion-reduce:animate-none"
        >
          <AlertDialogPrimitive.Title className="font-display text-lg font-semibold break-words">
            Delete {name}?
          </AlertDialogPrimitive.Title>
          <AlertDialogPrimitive.Description className="text-muted-foreground text-sm break-words">
            Move «{name}» to the trash? It goes to .trash in your learning folder.
          </AlertDialogPrimitive.Description>
          {trash.isError && (
            <Alert variant="destructive">
              <AlertDescription>{errorMessage(trash.error)}</AlertDescription>
            </Alert>
          )}
          <div className="flex justify-end gap-2">
            <AlertDialogPrimitive.Cancel asChild>
              <Button variant="outline">Cancel</Button>
            </AlertDialogPrimitive.Cancel>
            {/* Locked while sending with aria-disabled, not disabled: focus stays on it. */}
            <Button
              variant="destructive"
              aria-disabled={trash.isPending || undefined}
              onClick={() => {
                if (!trash.isPending) trash.mutate({ params: { query: { path: node.path } } })
              }}
            >
              Move to trash
            </Button>
          </div>
        </AlertDialogPrimitive.Content>
      </AlertDialogPrimitive.Portal>
    </AlertDialogPrimitive.Root>
  )
}
