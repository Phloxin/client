/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */

// A row of mutually exclusive buttons (.picker-segment, styled in ScreenSourcePicker.css), keyed
// by value, with the one equal to `value` active. `options` are { value, label, title? };
// `onChange(value)` gets a clicked button's value.
export default function PickerSegment({ options, value, onChange }) {
  return (
    <div className="picker-segment">
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          className={`picker-segment-btn${option.value === value ? ' active' : ''}`}
          data-tooltip={option.title}
          aria-label={option.title}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  )
}
