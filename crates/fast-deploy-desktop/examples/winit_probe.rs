//! 临时诊断程序：打印 winit 收到的每一个窗口事件，用来判断"投递的鼠标消息有没有到 winit"。
//! 验证完即删，不进产品代码。
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

#[derive(Default)]
struct Probe {
    window: Option<Window>,
}

impl ApplicationHandler for Probe {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let w = event_loop
            .create_window(Window::default_attributes().with_title("Winit Probe"))
            .unwrap();
        println!("[probe] window created");
        self.window = Some(w);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::CursorMoved { position, .. } => {
                println!("[probe] CursorMoved {:.1},{:.1}", position.x, position.y);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                println!("[probe] MouseInput {button:?} {state:?}");
            }
            WindowEvent::MouseWheel { delta, .. } => {
                println!("[probe] MouseWheel {delta:?}");
            }
            WindowEvent::KeyboardInput { event: e, .. } => {
                println!("[probe] Key {:?} {:?}", e.logical_key, e.state);
            }
            WindowEvent::CloseRequested => {
                println!("[probe] CloseRequested");
                event_loop.exit();
            }
            WindowEvent::Focused(f) => println!("[probe] Focused {f}"),
            WindowEvent::RedrawRequested => {}
            _ => {}
        }
        let _ = ElementState::Pressed;
    }
}

fn main() {
    let event_loop = EventLoop::new().unwrap();
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut probe = Probe::default();
    event_loop.run_app(&mut probe).unwrap();
}
