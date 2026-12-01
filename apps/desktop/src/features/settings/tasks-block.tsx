import { useState } from 'react'

import { TaskRow } from './task-row'
import type { LlmSettings, LlmTask } from './use-llm'

/**
 * Which provider and model each AI task runs on. A row starts again from the saved settings
 * whenever its task changes (a save, a reset), so what it shows is always what is saved or being
 * edited.
 */
export function TasksBlock({ settings }: { settings: LlmSettings }) {
  const [saved, setSaved] = useState<LlmTask>()

  return (
    <section aria-labelledby="tasks-title" className="flex flex-col">
      <h3 id="tasks-title" className="font-display text-lg font-semibold">
        Tasks
      </h3>
      <div className="divide-y border-b">
        {settings.tasks.map((task) => (
          <div key={task.task}>
            <TaskRow
              key={`${task.provider_id ?? ''}:${task.model ?? ''}`}
              task={task}
              providers={settings.providers}
              onSaved={() => {
                setSaved(task.task)
              }}
            />
            {saved === task.task && (
              <p role="status" className="text-success -mt-2 pb-4 text-sm font-medium">
                Saved. It applies from the next conversation.
              </p>
            )}
          </div>
        ))}
      </div>
    </section>
  )
}
