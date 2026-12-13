import type * as React from "react"
import { DayPicker } from "react-day-picker"
import { enUS, vi } from "react-day-picker/locale"
import "react-day-picker/style.css"
import { useTranslation } from "react-i18next"

import { cn } from "@/lib/utils"

/**
 * A month calendar (react-day-picker) in the app's language: Vietnamese
 * month and day names with weeks from Monday, English (US) from Sunday.
 * Arrow keys move between days; Enter / Space picks one.
 */
function Calendar({ className, ...props }: React.ComponentProps<typeof DayPicker>) {
  const { i18n } = useTranslation()
  return (
    <DayPicker
      locale={i18n.language === "vi" ? vi : enUS}
      className={cn("nc-calendar text-sm", className)}
      {...props}
    />
  )
}

export { Calendar }
