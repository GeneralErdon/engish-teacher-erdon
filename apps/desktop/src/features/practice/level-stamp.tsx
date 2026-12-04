import { Stamp } from '@/components/stamp'
import { cn } from '@/lib/utils'

/** The learner's level as a round blue entry stamp: a small "Level" over the code. */
export function LevelStamp({ level, className }: { level: string; className?: string }) {
  return (
    <Stamp
      ink="blue"
      shape="round"
      label={`Level ${level}`}
      className={cn('size-14 gap-0.5', className)}
    >
      <span className="text-[0.5rem] tracking-[0.22em]">Level</span>
      <span className="text-lg leading-none tracking-normal">{level}</span>
    </Stamp>
  )
}
