/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */

// A settings row with a switch at its end: the label, bound to the switch by `id`, then
// `children` (the row's description). `onChange(checked)` gets the switch's new state;
// `className` adds classes after the row's own.
export default function SettingsToggleRow({
  id,
  label,
  checked,
  disabled,
  onChange,
  className,
  children
}) {
  return (
    <div className={`settings-section settings-toggle-row${className ? ` ${className}` : ''}`}>
      <div className="settings-toggle-copy">
        <label htmlFor={id}>{label}</label>
        {children}
      </div>
      <label className="toggle-switch">
        <input
          type="checkbox"
          id={id}
          checked={checked}
          disabled={disabled}
          onChange={(e) => onChange(e.target.checked)}
        />
        <span className="toggle-slider" />
      </label>
    </div>
  )
}
