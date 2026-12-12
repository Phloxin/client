import { Routes, Route } from 'react-router-dom'
import { MotionConfig } from 'motion/react'
import Main from './pages/Main'
import Settings from './pages/Settings'
import Popout from './pages/Popout'
import TooltipLayer from './components/TooltipLayer'

function App() {
  return (
    // reducedMotion="user" makes every Motion animation respect the OS
    // prefers-reduced-motion setting on top of the in-app toggles.
    <MotionConfig reducedMotion="user">
      <Routes>
        <Route path="/" element={<Main />} />
        <Route path="/settings" element={<Settings />} />
        <Route path="/popout" element={<Popout />} />
      </Routes>
      {/* Serves every `data-tooltip` in whichever window this App is. */}
      <TooltipLayer />
    </MotionConfig>
  )
}

export default App
